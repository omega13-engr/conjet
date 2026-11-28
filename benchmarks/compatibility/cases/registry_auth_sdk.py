"""Send one bounded authenticated pull with the pinned Docker SDK."""

import json
import sys

import docker
from docker.auth import encode_header


def main():
    if docker.__version__ != '7.1.0':
        raise RuntimeError('registry pull requires Docker SDK 7.1.0')
    endpoint, repository, tag = sys.argv[1:]
    if not endpoint.startswith('unix://'):
        raise ValueError('registry probe requires a private Unix socket')
    config = json.loads(sys.stdin.buffer.read(8192))
    auth = config['auth']
    forbidden = [*config['forbidden'], encode_header(auth).decode('ascii')]
    if not all(isinstance(value, str) and value for value in forbidden):
        raise ValueError('invalid synthetic redaction values')

    with docker.APIClient(base_url=endpoint, version='1.44', timeout=35) as client:
        status = None
        response = []
        try:
            for index, row in enumerate(client.pull(repository, tag=tag, platform='linux/arm64',
                                                   auth_config=auth, stream=True, decode=True)):
                if index >= 64:
                    raise RuntimeError('registry pull report exceeded the fixture bound')
                response.append(json.dumps(row))
                if row.get('error') or row.get('errorDetail'):
                    status = 'error'
        except docker.errors.APIError as error:
            status = error.status_code
            response.append(str(error))

    joined = '\n'.join(response)
    leaked = any(value in joined for value in forbidden)
    auth_failure = any(term in joined.lower() for term in
                       ('unauthoriz', 'authentication', 'credential', 'invalid token', 'denied'))
    print(json.dumps({'status': status, 'credential_echoed': leaked, 'authentication_failure': auth_failure}))


if __name__ == '__main__':
    main()
