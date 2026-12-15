"""Helpers for real, single-node Swarm fixtures on an owned Docker endpoint."""
import json
import time
from contextlib import contextmanager
from urllib.parse import urlencode

from support import API, demultiplex


class Manager:
    def __init__(self, test, session, node):
        self.test, self.session, self.node = test, session, node

    def request(self, method, route, expected, body=None):
        status, raw = self.session.request(method, API + route, body)
        self.test.assertIn(status, (expected,) if type(expected) is int else expected, route)
        return json.loads(raw) if raw else None

    def wait(self, observe, accept, description, seconds=45):
        until = time.monotonic() + self.session.remaining_timeout(seconds)
        while True:
            state = observe()
            if accept(state):
                return state
            remaining = until - time.monotonic()
            self.test.assertGreater(remaining, 0, description)
            time.sleep(min(0.05, remaining))

    def tasks(self, identity):
        filters = urlencode({'filters': json.dumps({'service': [identity]})})
        return self.request('GET', '/tasks?' + filters, 200)

    def current(self, identity, mode='running'):
        return [task for task in self.tasks(identity)
                if task['DesiredState'] == mode and task['Status']['State'] == mode]

    def logs(self, task):
        container = task['Status']['ContainerStatus']['ContainerID']
        self.test.assertRegex(container, r'^[0-9a-f]{64}$')
        status, raw = self.session.request('GET', API + '/containers/' + container
                                           + '/logs?stdout=1&stderr=1')
        self.test.assertEqual(status, 200, raw[:256])
        return demultiplex(self.test, raw)

    def specification(self, image, name, script, mode=None):
        return {
            'Name': name,
            'TaskTemplate': {
                'ContainerSpec': {'Image': image, 'Init': True, 'Command': ['/bin/sh', '-ec'], 'Args': [script]},
                'Placement': {'Constraints': ['node.id==' + self.node]},
                'RestartPolicy': {'Condition': 'none'},
            },
            'Mode': {'Replicated': {'Replicas': 1}} if mode is None else mode,
            'EndpointSpec': {'Mode': 'dnsrr'},
        }

    @contextmanager
    def service(self, specification):
        identity = self.request('POST', '/services/create', 201, specification)['ID']
        self.test.assertRegex(identity, r'^[0-9a-z]{25}$')
        try:
            yield identity
        finally:
            ids = [task['Status'].get('ContainerStatus', {}).get('ContainerID')
                   for task in self.tasks(identity)]
            self.request('DELETE', '/services/' + identity, (200, 404))
            self.request('GET', '/services/' + identity, 404)
            for container in filter(None, ids):
                path = API + '/containers/' + container + '/json'
                self.wait(lambda path=path: self.session.request('GET', path)[0], lambda code: code == 404,
                          'Swarm left a task container')

    def version(self, identity):
        return self.request('GET', '/services/' + identity, 200)['Version']['Index']

    def inspect(self, identity):
        return self.request('GET', '/services/' + identity, 200)

    def update(self, identity, specification):
        query = urlencode({'version': self.version(identity)})
        self.request('POST', '/services/' + identity + '/update?' + query, 200, specification)


@contextmanager
def manager(test, session):
    operations = Manager(test, session, None)

    def swarm():
        return operations.request('GET', '/info', 200).get('Swarm', {})

    test.assertEqual(swarm().get('LocalNodeState'), 'inactive')
    known_networks = operations.request('GET', '/networks', 200)
    original = {network['Id'] for network in known_networks}
    try:
        operations.node = operations.request('POST', '/swarm/init', 200, {
            'ListenAddr': '127.0.0.1:2377', 'AdvertiseAddr': '127.0.0.1:2377',
        })
        test.assertRegex(operations.node, r'^[0-9a-z]{25}$')
        operations.wait(swarm, lambda state: state.get('ControlAvailable') is True,
                        'Swarm manager did not activate')
        yield operations
    finally:
        if swarm().get('LocalNodeState') == 'active':
            operations.request('POST', '/swarm/leave?force=1', 200)
        test.assertEqual(swarm().get('LocalNodeState'), 'inactive')
        remaining = operations.request('GET', '/networks', 200)
        added = [network for network in remaining if network['Id'] not in original]
        for network in added:
            test.assertIn(network['Name'], ('ingress', 'docker_gwbridge'))
            route = '/networks/' + network['Id']
            state = operations.request('GET', route, (200, 404))
            if state and 'Containers' in state:
                test.assertFalse(state['Containers'])
            operations.request('DELETE', route, (204, 404))
        test.assertEqual({network['Id'] for network in operations.request('GET', '/networks', 200)}, original)
