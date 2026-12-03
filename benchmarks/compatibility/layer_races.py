"""Live cancellation and create/prune checks inside an owned startup fixture."""
import concurrent.futures
import http.client
import json
import socket
import sys
import time
from contextlib import closing
from contextvars import copy_context

from .run import remaining_case_timeout


def exercise(endpoint, archive, docker, report):
    class Connection(http.client.HTTPConnection):
        def connect(self):
            self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.sock.settimeout(remaining_case_timeout(30))
            self.sock.connect(str(endpoint))

    def request(method, path, body=None):
        with closing(Connection('localhost')) as connection:
            connection.request(method, path, body=json.dumps(body) if body else None,
                               headers={'Content-Type': 'application/json'})
            response = connection.getresponse()
            data = response.read()
            return response.status, json.loads(data) if data else None, time.monotonic()

    def create(name, image):
        result = request('POST', '/containers/create?name=' + name,
                         {'Image': image, 'Cmd': ['/bin/sh', '-c', 'sleep 60']})
        if result[0] != 201:
            raise AssertionError(f'create failed: {result[:2]}')
        return result

    names = ['layer-ready', 'layer-cancel', 'layer-duplicate-a', 'layer-duplicate-b']
    try:
        docker('race-initial-prune', 'image', 'prune', '--all', '--force')
        docker('race-reload', 'load', '--input', archive)
        create(names[0], 'chum-mem-web:latest')
        with closing(Connection('localhost')) as abandoned:
            abandoned.request('POST', '/containers/create?name=' + names[1],
                              body=json.dumps({'Image': 'chum-mem-api:latest'}),
                              headers={'Content-Type': 'application/json'})
            time.sleep(0.1)
            # Drop the HTTP client while cold content preparation is active.
            abandoned.close()
        released_by = time.monotonic() + remaining_case_timeout(5)
        while True:
            released = request('POST', '/images/prune')
            if released[0] == 200:
                break
            if released[0] != 409 or time.monotonic() >= released_by:
                raise AssertionError('cancelled preparation did not release its pins')
            time.sleep(0.05)
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            pending = [pool.submit(copy_context().run, create, name, 'chum-mem-api:latest')
                       for name in names[2:]]
            time.sleep(0.1)
            prune = request('POST', '/images/prune')
            ready = request('POST', '/containers/layer-ready/start')
            completed = [future.result(timeout=remaining_case_timeout(30)) for future in pending]
        if prune[0] != 409:
            raise AssertionError(f'prune did not respect preparation pins: {prune[:2]}')
        if ready[0] != 204 or ready[2] >= min(result[2] for result in completed):
            raise AssertionError('ready-image start did not finish ahead of cold preparations')
        if completed[0][1]['Id'] == completed[1][1]['Id']:
            raise AssertionError('concurrent creates did not produce distinct containers')
        if request('GET', '/containers/layer-cancel/json')[0] != 404:
            raise AssertionError('cancelled create published a container')
        report['layer_races'] = {
            'cancelled_create_absent': True, 'duplicate_creates_succeeded': True,
            'prune_rejected_while_pinned': True, 'ready_start_ahead_of_cold_preparations': True,
            'ready_lead_seconds': min(result[2] for result in completed) - ready[2],
        }
    finally:
        failed = sys.exc_info()[0] is not None
        docker('race-remove', 'rm', '--force', *names, checked=False)
        cleaned = docker('race-final-prune', 'image', 'prune', '--all', '--force', checked=False)
        report['layer_race_cleanup'] = cleaned.returncode == 0
        if cleaned.returncode and not failed:
            raise AssertionError('race fixture image cleanup failed')
