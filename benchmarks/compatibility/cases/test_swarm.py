"""Docker Swarm lifecycle, workload, data and recovery contracts."""
import base64
from contextlib import ExitStack, closing
from datetime import datetime
import hashlib
import http.client
import json
import re
import time
import unittest
import uuid

from support import API, alpine, container, demultiplex, exec_command
from swarm_support import Manager, manager


class CompatibilityTests(unittest.TestCase):
    def test_single_node(self):
        'DC-080: Init and leave plus service create, inspect and remove expose correct task lifecycle.'
        session = self.compatibility
        name = 'conjet-swarm-canary-' + uuid.uuid4().hex[:12]
        proof = b'owned-swarm-task-ready\n'

        with alpine(self, session) as image, manager(self, session) as swarm:
            status = swarm.request('GET', '/info', 200)['Swarm']
            self.assertEqual((status['NodeID'], status['LocalNodeState'], status['Managers']),
                             (swarm.node, 'active', 1))
            node = swarm.request('GET', '/nodes/' + swarm.node, 200)
            self.assertEqual((node['ID'], node['Spec']['Role'], node['ManagerStatus']['Leader']),
                             (swarm.node, 'manager', True))
            specification = swarm.specification(
                image, name, 'printf "%s\\n" owned-swarm-task-ready; exec /bin/sleep 120')
            with swarm.service(specification) as identity:
                observed = swarm.inspect(identity)
                self.assertEqual((observed['ID'], observed['Spec']['Name']), (identity, name))
                self.assertEqual(observed['Spec']['Mode'], {'Replicated': {'Replicas': 1}})
                self.assertEqual(observed['Spec']['TaskTemplate']['ContainerSpec']['Image'], image)
                self.assertGreater(observed['Version']['Index'], 0)
                tasks = swarm.wait(lambda: swarm.current(identity), lambda items: len(items) == 1,
                                   'neutral Swarm task did not start')
                task, = tasks
                self.assertEqual((task['ServiceID'], task['NodeID'], task['DesiredState']),
                                 (identity, swarm.node, 'running'))
                container_id = task['Status']['ContainerStatus']['ContainerID']
                detail = swarm.request('GET', '/containers/' + container_id + '/json', 200)
                self.assertEqual(detail['Id'], container_id)
                self.assertIs(detail['State']['Running'], True)
                self.assertEqual(swarm.logs(task), (proof, b''))
        session.record({'one_elected_manager': True, 'requested_replica_created': True,
                        'task_marker': proof.decode().strip(), 'task_removed_with_service': True,
                        'node_left_swarm': True})

    def test_update_rollback(self):
        'DC-081: Rolling service update, failure rollback, replicas and job modes follow declared policy.'
        session = self.compatibility
        prefix = 'conjet-swarm-update-' + uuid.uuid4().hex[:12]
        # SwarmKit waits after each slot, then monitors the completed rollout.
        # Keep a distinct interval for observing the first replacement.
        settings = {'Parallelism': 1, 'Order': 'start-first', 'Delay': 500_000_000,
                    'Monitor': 2_000_000_000,
                    'FailureAction': 'rollback', 'MaxFailureRatio': 0}
        with alpine(self, session) as image, manager(self, session) as swarm:
            service_mode = {'Replicated': {'Replicas': 2}}

            def spec(marker, script=None):
                command = script or f'printf "%s\\n" {marker}; exec /bin/sleep 120'
                model = swarm.specification(image, prefix, command, service_mode)
                model['TaskTemplate']['ContainerSpec']['StopGracePeriod'] = 1_000_000_000
                model['UpdateConfig'] = settings
                model['RollbackConfig'] = {'Parallelism': 1, 'FailureAction': 'pause',
                                           'Monitor': 1_000_000_000}
                return model

            def ready(identity, marker, *, status=None):
                def observe():
                    if status is None:
                        observe_job()
                    record = swarm.inspect(identity)
                    candidates = swarm.current(identity)
                    matching = [task for task in candidates if marker in
                                task['Spec']['ContainerSpec']['Args'][0]]
                    return record, matching

                record, tasks = swarm.wait(
                    observe, lambda pair: len(pair[1]) == 2 and (status is None or
                        pair[0].get('UpdateStatus', {}).get('State') == status),
                    f'expected running replicas and service state {status}')
                self.assertEqual({task['Slot'] for task in tasks}, {1, 2})
                self.assertEqual({task['NodeID'] for task in tasks}, {swarm.node})
                for task in tasks:
                    self.assertEqual(swarm.logs(task), ((marker + '\n').encode(), b''))
                return record, {task['ID'] for task in tasks}

            # Start both independent jobs with the baseline. Sample the replicated
            # job during rollout so a fast job cannot finish between observations.
            mode = {'ReplicatedJob': {'MaxConcurrent': 1, 'TotalCompletions': 3}}
            job = swarm.specification(image, prefix + '-job',
                                      'printf "%s\\n" fixture-job; /bin/sleep 1', mode)
            global_mode = {'GlobalJob': {}}
            global_job = swarm.specification(image, prefix + '-global-job',
                                             'printf "%s\\n" fixture-global-job', global_mode)
            peak = 0

            def observe_job():
                nonlocal peak
                entries = swarm.tasks(job_id)
                peak = max(peak, sum(entry['Status']['State'] == 'running' for entry in entries))
                return [entry for entry in entries if entry['Status']['State'] == 'complete']

            def verify_jobs():
                complete = swarm.wait(observe_job, lambda entries: len(entries) == 3,
                                      'replicated job did not finish three real tasks')
                self.assertEqual((len({item['ID'] for item in complete}), peak), (3, 1))
                self.assertEqual(swarm.inspect(job_id)['Spec']['Mode'], mode)
                for task in complete:
                    self.assertEqual(task['Status']['ContainerStatus']['ExitCode'], 0)
                    self.assertEqual(swarm.logs(task), (b'fixture-job\n', b''))

                complete = swarm.wait(lambda: swarm.tasks(global_id), lambda tasks: len(tasks) == 1
                                      and tasks[0]['Status']['State'] == 'complete',
                                      'global job did not complete on the eligible node')
                task, = complete
                self.assertEqual(task['NodeID'], swarm.node)
                self.assertEqual(task['Status']['ContainerStatus']['ExitCode'], 0)
                self.assertEqual(swarm.inspect(global_id)['Spec']['Mode'], global_mode)
                self.assertEqual(swarm.logs(task), (b'fixture-global-job\n', b''))

            initial = spec('fixture-baseline')
            updated = spec('fixture-updated')
            with swarm.service(initial) as identity, ExitStack() as jobs:
                job_id = jobs.enter_context(swarm.service(job))
                global_id = jobs.enter_context(swarm.service(global_job))
                first, old_tasks = ready(identity, 'fixture-baseline')
                swarm.update(identity, updated)

                def replacements():
                    tasks = swarm.tasks(identity)
                    session.runtime_measurements['rolling_update_task_states'] = [
                        {'slot': task['Slot'], 'id': task['ID'], 'desired': task['DesiredState'],
                         'status': task['Status']} for task in tasks
                    ]
                    old = [task for task in tasks if task['ID'] in old_tasks]
                    new = [task for task in tasks if task['ID'] not in old_tasks]
                    return old, new

                def one_slot_updated(pair):
                    observe_job()
                    old, new = pair
                    if len(new) != 1 or new[0]['Status']['State'] != 'running':
                        return False
                    return any(task['Slot'] != new[0]['Slot'] and task['DesiredState'] == 'running'
                               and task['Status']['State'] == 'running' for task in old)

                swarm.wait(replacements, one_slot_updated,
                           'expected one replacement to run while the other original slot remained active')
                verify_jobs()
                # Release all four completed job containers before the failed
                # revision needs a new slot alongside the rollout history.
                jobs.close()
                second, new_tasks = ready(identity, 'fixture-updated', status='completed')
                self.assertTrue(old_tasks.isdisjoint(new_tasks))
                self.assertGreater(second['Version']['Index'], first['Version']['Index'])
                self.assertEqual({key: second['Spec']['UpdateConfig'].get(key, 0) for key in settings},
                                 settings)

                old, new = swarm.wait(replacements, lambda pair: len(pair[0]) == 2 and all(
                    task['Status']['State'] == 'shutdown' for task in pair[0]),
                    'expected both original tasks to shut down after replacement')
                originals = {task['Slot']: task for task in old}
                self.assertEqual({task['ID'] for task in new}, new_tasks)
                rollout_times = {}
                for task in new:
                    slot = task['Slot']
                    started_at = task['Status']['Timestamp']
                    stopped_at = originals[slot]['Status']['Timestamp']
                    rollout_times[slot] = {'replacement_running': started_at, 'original_shutdown': stopped_at}
                    running = datetime.fromisoformat(started_at)
                    stopped = datetime.fromisoformat(stopped_at)
                    self.assertLess(running, stopped, f"slot {task['Slot']} did not start before stopping")
                session.runtime_measurements['rolling_update_timestamps'] = rollout_times

                self.assertEqual({key: second['Spec']['RollbackConfig'][key]
                                  for key in updated['RollbackConfig']}, updated['RollbackConfig'])
                failing = spec('fixture-failure', 'printf "%s\\n" fixture-failure; exit 19')
                swarm.update(identity, failing)
                third, survivors = ready(identity, 'fixture-updated', status='rollback_completed')
                self.assertGreater(third['Version']['Index'], second['Version']['Index'])
                self.assertEqual(third['Spec']['TaskTemplate']['ContainerSpec']['Args'],
                                 updated['TaskTemplate']['ContainerSpec']['Args'])
                history = swarm.tasks(identity)
                failed = [entry for entry in history if
                          'fixture-failure' in entry['Spec']['ContainerSpec']['Args'][0]
                          and entry['Status']['State'] == 'failed']
                self.assertTrue(failed, [(entry['Status']['State'], entry['Status'].get('Err'),
                                          entry['Status'].get('ContainerStatus', {}).get('ExitCode'))
                                         for entry in history])
                self.assertTrue(any(entry['Status']['ContainerStatus']['ExitCode'] == 19 for entry in failed))
                self.assertTrue(survivors.isdisjoint({entry['ID'] for entry in failed}))

        session.record({'replicas': 2, 'updated_tasks_changed': True,
                        'serial_start_first': True, 'global_job_completed_on_eligible_node': True,
                        'failed_revision_rolled_back': True, 'replicated_job_completed': 3,
                        'replicated_job_peak_running': 1})

    def test_secrets_configs(self):
        'DC-082: Service secrets and configs have expected permissions, lifecycle and access restrictions.'
        session = self.compatibility
        name = 'conjet-swarm-data-' + uuid.uuid4().hex[:12]
        secret_bytes, config_bytes = b'disposable fixture bytes\n', b'fixture=true\n'
        secret_hash, config_hash = (hashlib.sha256(blob).hexdigest() for blob in (secret_bytes, config_bytes))
        secret_path = '/run/secrets/fixture-data'
        config_path = '/owned-fixture.conf'
        expected = ('1234:2345:400\n1234:2345:440\n' + secret_hash + '\n' + config_hash + '\n').encode()

        with alpine(self, session) as image, manager(self, session) as swarm:
            identities = {}
            try:
                for kind, data in (('secrets', secret_bytes), ('configs', config_bytes)):
                    identities[kind] = swarm.request('POST', '/' + kind + '/create', 201, {
                        'Name': name + '-' + kind, 'Data': base64.b64encode(data).decode(),
                    })['ID']
                secret = swarm.request('GET', '/secrets/' + identities['secrets'], 200)
                self.assertNotIn('Data', secret['Spec'])
                config = swarm.request('GET', '/configs/' + identities['configs'], 200)
                self.assertEqual(base64.b64decode(config['Spec']['Data'], validate=True), config_bytes)
                test_script = (
                    f'for file in {secret_path} {config_path}; do '
                    'if chmod u+w "$file" 2>/dev/null; then exit 91; fi; done; '
                    f'for file in {secret_path} {config_path}; do /bin/busybox stat -c "%u:%g:%a" "$file"; done; '
                    f'for file in {secret_path} {config_path}; do /bin/busybox sha256sum "$file" '
                    '| /bin/busybox cut -d " " -f1; done; exec /bin/sleep 120'
                )
                service = swarm.specification(image, name, test_script)
                container = service['TaskTemplate']['ContainerSpec']
                container['User'] = '1234:2345'
                container['Secrets'] = [{
                    'SecretID': identities['secrets'], 'SecretName': name + '-secrets',
                    'File': {'Name': 'fixture-data', 'UID': '1234', 'GID': '2345', 'Mode': 0o400},
                }]
                container['Configs'] = [{
                    'ConfigID': identities['configs'], 'ConfigName': name + '-configs',
                    'File': {'Name': config_path, 'UID': '1234', 'GID': '2345', 'Mode': 0o440},
                }]
                negative = swarm.specification(image, name + '-other',
                    f'test ! -e {secret_path}; test ! -e {config_path}; '
                    'printf "%s\\n" isolated; exec /bin/sleep 120')
                with swarm.service(service) as reader, swarm.service(negative) as outsider:
                    active = []
                    for identity in (reader, outsider):
                        def running():
                            entries = swarm.tasks(identity)
                            for entry in entries:
                                task_status = entry['Status']
                                if task_status['State'] in ('rejected', 'failed'):
                                    diagnosis = {
                                        key: task_status.get(key) for key in ('State', 'Message', 'Err', 'ContainerStatus')
                                    }
                                    identifier = (task_status.get('ContainerStatus') or {}).get('ContainerID')
                                    if identifier:
                                        status, raw = session.request('GET', API + '/containers/' + identifier +
                                                                     '/logs?stdout=true&stderr=true')
                                        diagnosis['logs_status'] = status
                                        if status == 200:
                                            diagnosis['logs'] = [part[:1600].decode(errors='replace')
                                                                 for part in demultiplex(self, raw)]
                                    self.fail('Swarm task failed to start: ' + json.dumps(diagnosis))
                            return swarm.current(identity)

                        (task,) = swarm.wait(running, lambda entries: len(entries) == 1,
                                             'Swarm canary is not running')
                        active.append(task)
                    self.assertEqual(swarm.logs(active[0]), (expected, b''))
                    self.assertEqual(swarm.logs(active[1]), (b'isolated\n', b''))
                    target = active[0]['Status']['ContainerStatus']['ContainerID']
                    denied, raw = session.request('PUT', API + f'/conjet/swarm/tasks/{target}/files', [])
                    expected_denial = (403 if session.connection.server_version['platform'] == 'Conjet Native OCI'
                                       else 404)
                    self.assertEqual(denied, expected_denial, raw)
                    for kind, identity in identities.items():
                        status, raw = session.request('DELETE', API + '/' + kind + '/' + identity)
                        self.assertIn(status, (400, 409, 500), 'cannot remove an in-use reference')
                        self.assertRegex(json.loads(raw)['message'].lower(), r'in use|used by')
            finally:
                for kind, identity in identities.items():
                    route = '/' + kind + '/' + identity
                    swarm.request('DELETE', route, (204, 404))
                    swarm.request('GET', route, 404)
        session.record({'isolated_service_received_no_files': True, 'service_ref_prevents_removal': True,
                        'read_only_projected_files': True, 'untrusted_file_staging_denied': True,
                        'secret_mode': '0400', 'config_mode': '0440', 'uid_gid': '1234:2345',
                        'secret_sha256': secret_hash, 'config_sha256': config_hash})

    def test_overlay_routing(self):
        'DC-083: Verify two remote tasks over overlay DNS, the service VIP and the routing mesh on an owned three-node cluster.'
        session = self.compatibility
        name = 'conjet-overlay-' + uuid.uuid4().hex[:12]
        service_name, network_name = name + '-app', name + '-net'
        fixture_body = b'owned-overlay-vip-response'
        published = 23830

        with session.owned_swarm_nodes() as nodes:
            peers = [type(session)(node.connection) for node in nodes]
            engines = [Manager(self, peer, None) for peer in peers]
            manager, *workers = engines
            members = []
            network = service = None
            try:
                manager.node = manager.request('POST', '/swarm/init', 200, {
                    'ListenAddr': '0.0.0.0:2377', 'AdvertiseAddr': nodes[0].address + ':2377',
                    'DataPathAddr': nodes[0].address,
                })
                members.append(manager)
                tokens = manager.request('GET', '/swarm', 200)['JoinTokens']
                for node, worker in zip(nodes[1:], workers, strict=True):
                    node.verify_control_to(nodes[0])
                    joining = Manager(self, type(session)(node.connection.peer(timeout=30)), None)
                    joining.request('POST', '/swarm/join', 200, {
                        'ListenAddr': '0.0.0.0:2377', 'AdvertiseAddr': node.address + ':2377',
                        'DataPathAddr': node.address, 'RemoteAddrs': [nodes[0].address + ':2377'],
                        'JoinToken': tokens['Worker'],
                    })
                    members.append(worker)
                    worker.node = worker.request('GET', '/info', 200)['Swarm']['NodeID']
                cluster = manager.wait(lambda: manager.request('GET', '/nodes', 200),
                                       lambda rows: len(rows) == 3 and all(
                                           row['Status']['State'] == 'ready' for row in rows),
                                       'three independently owned Swarm nodes did not converge')
                self.assertEqual({row['ID'] for row in cluster}, {item.node for item in engines})
                network = manager.request('POST', '/networks/create', 201, {
                    'Name': network_name, 'Driver': 'overlay', 'Attachable': True,
                })['Id']
                script = r'''
cat >/tmp/serve <<'REPLY'
#!/bin/sh
while IFS= read -r row && [ "$row" != "$(printf '\r')" ]; do :; done
printf 'HTTP/1.0 200 OK\r\nContent-Length: 26\r\n\r\nowned-overlay-vip-response'
REPLY
chmod 755 /tmp/serve
exec /bin/busybox nc -ll -p 18080 -e /tmp/serve
'''
                worker_image = nodes[0].owner.image
                service = manager.request('POST', '/services/create', 201, {
                    'Name': service_name,
                    'TaskTemplate': {
                        'ContainerSpec': {'Image': worker_image, 'Command': ['/bin/sh', '-ec'],
                                          'Args': [script]},
                        'Networks': [{'Target': network}],
                        'Placement': {'Constraints': ['node.role==worker'], 'MaxReplicas': 1},
                        'RestartPolicy': {'Condition': 'none'},
                    },
                    'Mode': {'Replicated': {'Replicas': 2}},
                    'EndpointSpec': {'Mode': 'vip',
                                     'Ports': [{'Protocol': 'tcp', 'TargetPort': 18080,
                                                'PublishedPort': published, 'PublishMode': 'ingress'}]},
                })['ID']
                tasks = manager.wait(lambda: manager.current(service), lambda rows: len(rows) == 2,
                                     'remote overlay tasks did not come up')
                self.assertEqual({item['NodeID'] for item in tasks}, {member.node for member in workers})
                vip, = [row['Addr'].split('/')[0] for row in manager.inspect(service)['Endpoint']['VirtualIPs']
                        if row['NetworkID'] == network]
                addresses = {route.split('/')[0] for item in tasks for attachment in item['NetworksAttachments']
                             if attachment['Network']['ID'] == network for route in attachment['Addresses']}
                self.assertEqual(len(addresses), 2)
                self.assertNotIn(vip, addresses)
                with container(self, peers[0], name + '-client', {'Image': worker_image,
                        'Cmd': ['/bin/sleep', '90'], 'HostConfig': {'NetworkMode': network_name}}) as (reader, _):
                    manager.request('POST', reader.removeprefix(API) + '/start', 204)
                    for query, values in ((service_name, {vip}), ('tasks.' + service_name, addresses)):
                        code, output, errors = exec_command(self, peers[0], reader,
                                                            ['/bin/busybox', 'nslookup', query])
                        self.assertEqual((code, errors), (0, b''), output)
                        found = set(re.findall(rb'(?m)^Address:\s+([0-9.]+)\s*$', output))
                        self.assertEqual(found, {item.encode() for item in values})
                    for target in (vip, *sorted(addresses)):
                        retrieved = exec_command(self, peers[0], reader, [
                            '/bin/busybox', 'wget', '-q', '-T', '4', '-O', '-',
                            'http://' + target + ':18080/',
                        ])
                        self.assertEqual(retrieved, (0, fixture_body, b''))

                # The manager has no service replica. Its ingress must reach a worker.
                for index, destination in enumerate(nodes):
                    origin = nodes[(index + 1) % len(nodes)]
                    self.assertEqual(origin.fetch_ingress(destination, published), fixture_body)
            finally:
                try:
                    if service is not None:
                        containers = [(row['NodeID'], row['Status'].get('ContainerStatus', {}).get('ContainerID'))
                                      for row in manager.tasks(service)]
                        manager.request('DELETE', '/services/' + service, (200, 404))
                        for node, identifier in containers:
                            if identifier and node in {worker.node for worker in workers}:
                                owner = next(engine for engine in workers if engine.node == node)
                                manager.wait(lambda: owner.session.request(
                                    'GET', API + '/containers/' + identifier + '/json')[0],
                                    lambda code: code == 404, 'worker task survived service deletion')
                    if network is not None:
                        manager.wait(lambda: manager.session.request('DELETE', API + '/networks/' + network)[0],
                                     lambda code: code in (204, 404), 'overlay survived service deletion')
                finally:
                    for member in reversed(members):
                        member.request('POST', '/swarm/leave?force=1', 200)
                        self.assertEqual(member.request('GET', '/info', 200)['Swarm']['LocalNodeState'],
                                         'inactive')

        session.record({'three_owned_nodes': True, 'task_addresses_on_distinct_workers': True,
                        'dns_service_vip_and_task_addresses_verified': True,
                        'routing_mesh_forwarded_on_every_node': True, 'task_cleanup_verified': True})

    def test_quorum_recovery(self):
        'DC-084: Preserve three managers and unique replicated ownership across leader loss, minority partition and recovery.'
        session = self.compatibility
        name = 'conjet-swarm-data-quorum-' + uuid.uuid4().hex[:12]
        original = b'owned-raft-record-before-loss'
        later = b'owned-raft-record-after-election'

        def encoded(data):
            return base64.b64encode(data).decode('ascii')

        with session.owned_swarm_nodes() as nodes:
            peers = [type(session)(node.connection) for node in nodes]
            managers = [Manager(self, peer, None) for peer in peers]
            members = []
            records = {}

            def settled(candidates, excluded=None):
                timeout = time.monotonic() + session.remaining_timeout(45)
                while True:
                    for manager in candidates:
                        try:
                            # A follower can stall forwarding to the lost leader.
                            # Rotate among voters until one reports a unique successor.
                            probe = type(session)(manager.session.connection.peer(timeout=0.4))
                            status, raw = probe.request('GET', API + '/nodes')
                        except (OSError, http.client.HTTPException):
                            continue
                        if status == 200:
                            rows = json.loads(raw)
                            elected = [row['ID'] for row in rows if row.get('ManagerStatus', {}).get('Leader')]
                            if len(elected) == 1 and elected[0] != excluded:
                                for candidate in candidates:
                                    if candidate.node == elected[0]:
                                        return candidate
                    self.assertLess(time.monotonic(), timeout, 'owned Swarm majority did not elect a leader')
                    time.sleep(session.remaining_timeout(0.05))

            def add(manager, suffix, payload):
                record = manager.request('POST', '/configs/create', 201,
                                         {'Name': name + suffix, 'Data': encoded(payload)})
                self.assertRegex(record['ID'], r'^[0-9a-z]{25}$')
                self.assertNotIn(record['ID'], records)
                records[record['ID']] = suffix, payload

            def data(manager, identifier, fields):
                suffix, payload = fields
                observed = manager.request('GET', '/configs/' + identifier, 200)
                self.assertEqual((observed['ID'], observed['Spec']['Name']), (identifier, name + suffix))
                self.assertEqual(base64.b64decode(observed['Spec']['Data'], validate=True), payload)

            def verify_reopened_node(manager):
                # An owned listener can answer /version before its Raft
                # manager is ready to produce /info. Poll a fresh, verified
                # connection and still require the exact persisted identity.
                peer = type(session)(manager.session.connection.peer(timeout=2))

                def identity():
                    try:
                        return peer.request('GET', API + '/info')
                    except (TimeoutError, http.client.RemoteDisconnected):
                        return None

                def ready(result):
                    if result is None:
                        return False
                    code, payload = result
                    self.assertIn(code, (200, 503), payload)
                    return code == 200 and bool(json.loads(payload).get('Swarm', {}).get('NodeID'))

                _, payload = manager.wait(identity, ready, 'reopened manager did not report its identity',
                                          seconds=20)
                self.assertEqual(json.loads(payload)['Swarm']['NodeID'], manager.node)

            first = managers[0]
            try:
                first.node = first.request('POST', '/swarm/init', 200, {
                    'ListenAddr': '0.0.0.0:2377', 'AdvertiseAddr': nodes[0].address + ':2377',
                })
                members.append(first)
                tokens = first.request('GET', '/swarm', 200)['JoinTokens']
                for node, manager in zip(nodes[1:], managers[1:], strict=True):
                    node.verify_control_to(nodes[0])
                    joining = Manager(self, type(session)(node.connection.peer(timeout=30)), None)
                    joining.request('POST', '/swarm/join', 200, {
                        'ListenAddr': '0.0.0.0:2377', 'AdvertiseAddr': node.address + ':2377',
                        'RemoteAddrs': [nodes[0].address + ':2377'], 'JoinToken': tokens['Manager'],
                    })
                    members.append(manager)
                    manager.node = manager.request('GET', '/info', 200)['Swarm']['NodeID']
                leader = settled(managers)
                rows = leader.wait(lambda: leader.request('GET', '/nodes', 200),
                                   lambda rows: len(rows) == 3 and all(
                                       node['Spec']['Role'] == 'manager' and node['Status']['State'] == 'ready'
                                       and node.get('ManagerStatus', {}).get('Reachability') == 'reachable'
                                       for node in rows),
                                   'three owned managers did not reach quorum')
                self.assertEqual({row['ID'] for row in rows}, {value.node for value in managers})
                add(leader, '-original', original)
                stopped = nodes[managers.index(leader)]
                before_pid = stopped.daemon_pid()
                stopped.stop()
                majority = [manager for manager in managers if manager is not leader]
                successor = settled(majority, excluded=leader.node)
                add(successor, '-new-leader', later)
                self.assertNotEqual(stopped.start(), before_pid)
                leader.session.connection = stopped.connection
                verify_reopened_node(leader)
                successor.wait(lambda: successor.request('GET', '/nodes', 200),
                               lambda states: all(row.get('ManagerStatus', {}).get('Reachability') == 'reachable'
                                                  for row in states),
                               'restarted node did not regain voting reachability')
                stable = settled(managers)
                partitioned = nodes[managers.index(stable)]
                isolated_pid = partitioned.daemon_pid()
                with partitioned.partition():
                    healthy = [manager for manager in managers if manager is not stable]
                    # Submit the minority write while its former leader is cut
                    # off. Observe the majority election and commit independently.
                    payload = {'Name': name + '-isolated-write', 'Data': encoded(b'rejected minority write')}
                    with closing(stable.session.connection.peer(timeout=1)) as isolated:
                        isolated.request('POST', API + '/configs/create', json.dumps(payload).encode(),
                                         {'Content-Type': 'application/json'})
                        live = settled(healthy, excluded=stable.node)
                        for identifier, fields in records.items():
                            data(live, identifier, fields)
                        add(live, '-majority-only', b'owned-majority-partition-commit')
                        try:
                            with isolated.getresponse() as response:
                                self.assertIn(response.status, (500, 503))
                        except (TimeoutError, http.client.RemoteDisconnected):
                            pass
                    visible = [row['Spec']['Name'] for row in live.request('GET', '/configs', 200)]
                    self.assertNotIn(payload['Name'], visible)
                    # The timed-out client call is ambiguous. Reap the isolated
                    # daemon while its link is still down so it cannot retry or
                    # forward a command when the partition heals.
                    partitioned.stop()
                self.assertNotEqual(partitioned.start(), isolated_pid)
                stable.session.connection = partitioned.connection
                recovered = settled(healthy)
                partitioned.verify_control_to(nodes[managers.index(recovered)])

                def recovery_members():
                    states = recovered.request('GET', '/nodes', 200)
                    session.runtime_measurements['quorum_recovery_members'] = [
                        {'id': row['ID'], 'state': row['Status']['State'],
                         'reachability': row.get('ManagerStatus', {}).get('Reachability')}
                        for row in states
                    ]
                    return states

                recovered.wait(recovery_members, lambda states: len(states) == 3 and all(
                    row.get('ManagerStatus', {}).get('Reachability') == 'reachable' for row in states),
                    'partitioned manager did not rejoin quorum')
                nodes[managers.index(recovered)].verify_control_to(partitioned)

                verify_reopened_node(stable)
                for manager in managers:
                    for identifier, fields in records.items():
                        data(manager, identifier, fields)
                    owned_configs = [row for row in manager.request('GET', '/configs', 200)
                                     if row['Spec']['Name'].startswith(name + '-')]
                    self.assertEqual({row['ID'] for row in owned_configs}, set(records))
                    self.assertEqual(len(owned_configs), len(records))
            finally:
                active = [item for item, node in zip(managers, nodes, strict=True)
                          if node.connection is not None and item in members]
                if records and len(active) >= 2:
                    owner = settled(active)
                    for identifier in records:
                        owner.request('DELETE', '/configs/' + identifier, (200, 204, 404))
                for member in reversed(active):
                    member.request('POST', '/swarm/leave?force=1', 200)
        session.record({'three_managers_and_replaced_leader': True, 'majority_wrote_during_partition': True,
                        'minority_write_did_not_commit': True, 'restored_members_agreed_on_unique_state': True})
