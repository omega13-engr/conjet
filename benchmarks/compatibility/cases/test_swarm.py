"""Unimplemented conformance contracts; replace each failure with its real fixture."""
import base64
import hashlib
import json
import unittest
import uuid

from support import API, alpine, demultiplex
from swarm_support import manager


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
        settings = {'Parallelism': 1, 'Order': 'start-first', 'Monitor': 5_000_000_000,
                    'FailureAction': 'rollback', 'MaxFailureRatio': 0}
        with alpine(self, session) as image, manager(self, session) as swarm:
            service_mode = {'Replicated': {'Replicas': 2}}

            def spec(marker, script=None):
                command = script or f'printf "%s\\n" {marker}; exec /bin/sleep 120'
                model = swarm.specification(image, prefix, command, service_mode)
                model['UpdateConfig'] = settings
                model['RollbackConfig'] = {'Parallelism': 1, 'FailureAction': 'pause',
                                           'Monitor': 3_000_000_000}
                return model

            def ready(identity, marker, *, status=None):
                def observe():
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

            initial = spec('fixture-baseline')
            updated = spec('fixture-updated')
            with swarm.service(initial) as identity:
                first, old_tasks = ready(identity, 'fixture-baseline')
                swarm.update(identity, updated)
                second, new_tasks = ready(identity, 'fixture-updated', status='completed')
                self.assertTrue(old_tasks.isdisjoint(new_tasks))
                self.assertGreater(second['Version']['Index'], first['Version']['Index'])

                failing = spec('fixture-failure', 'printf "%s\\n" fixture-failure; exit 19')
                swarm.update(identity, failing)
                third, survivors = ready(identity, 'fixture-updated', status='rollback_completed')
                self.assertGreater(third['Version']['Index'], second['Version']['Index'])
                self.assertEqual(third['Spec']['TaskTemplate']['ContainerSpec']['Args'],
                                 updated['TaskTemplate']['ContainerSpec']['Args'])
                failed = [entry for entry in swarm.tasks(identity) if
                          'fixture-failure' in entry['Spec']['ContainerSpec']['Args'][0]
                          and entry['Status']['State'] == 'failed']
                self.assertTrue(failed)
                self.assertTrue(any(entry['Status']['ContainerStatus']['ExitCode'] == 19 for entry in failed))
                self.assertTrue(survivors.isdisjoint({entry['ID'] for entry in failed}))

            mode = {'ReplicatedJob': {'MaxConcurrent': 1, 'TotalCompletions': 3}}
            job = swarm.specification(image, prefix + '-job',
                                      'printf "%s\\n" fixture-job; /bin/sleep 1', mode)
            with swarm.service(job) as identity:
                peak = 0

                def observe():
                    nonlocal peak
                    entries = swarm.tasks(identity)
                    peak = max(peak, sum(entry['Status']['State'] == 'running' for entry in entries))
                    return [entry for entry in entries if entry['Status']['State'] == 'complete']

                complete = swarm.wait(observe, lambda entries: len(entries) == 3,
                                      'replicated job did not finish three real tasks')
                self.assertEqual((len({item['ID'] for item in complete}), peak), (3, 1))
                self.assertEqual(swarm.inspect(identity)['Spec']['Mode'], mode)
                for task in complete:
                    self.assertEqual(task['Status']['ContainerStatus']['ExitCode'], 0)
                    self.assertEqual(swarm.logs(task), (b'fixture-job\n', b''))
        session.record({'replicas': 2, 'updated_tasks_changed': True,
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
        'DC-083: Multi-node overlay discovery, VIP and routing mesh reach healthy tasks across nodes.'
        self.fail('UNIMPLEMENTED DC-083; no runtime compatibility evidence')

    def test_quorum_recovery(self):
        'DC-084: Three managers survive leader loss; partition and recovery preserve agreed state without duplicate ownership.'
        self.fail('UNIMPLEMENTED DC-084; no runtime compatibility evidence')
