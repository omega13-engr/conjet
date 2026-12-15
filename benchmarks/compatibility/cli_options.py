"""Probe installed flag parsers without dispatching operations to a daemon."""
import re
import subprocess
import time

# The final, deliberately unknown option must be rejected. Seeing its diagnostic
# demonstrates parsing advanced past the tested option, even for destructive verbs.
STOP = '--conjet-end-of-option-probe'
REACHED_STOP = re.compile(r'unknown flag: ' + re.escape(STOP) + r'(?:\s|$)')
VALUES = {
    'bytes': '64m', 'command': 'echo', 'config': 'source=probe', 'credential-spec': 'file://probe',
    'decimal': '1', 'duration': '1s', 'external-ca': 'protocol=cfssl,url=https://example.invalid',
    'filter': 'label=probe', 'float': '0.5', 'gpu-request': 'all', 'int': '1', 'ip': '127.0.0.1',
    'ipNetSlice': '192.0.2.0/24', 'ipSlice': '192.0.2.1', 'map': 'probe=value',
    'mount': 'type=volume,source=probe,target=/data', 'network': 'probe', 'node-addr': '127.0.0.1',
    'port': '8080:80', 'pref': 'spread=node.labels.probe', 'scale': 'probe=1', 'secret': 'source=probe',
    'stringToString': 'host=unix:///unused.sock', 'uint': '1', 'uint16': '100', 'uint32': '24',
    'ulimit': 'nofile=128:128', 'umask': '0022',
}
SAMPLES = {
    '--ip6': '2001:db8::1', '--attach': 'stdout', '--add-host': 'probe:192.0.2.1',
    '--platform': 'linux/arm64', '--volume': 'probe:/data', '--publish': '8080:80',
    '--restart': 'no', '--pull': 'never', '--progress': 'plain', '--ansi': 'never',
    '--detach-keys': 'ctrl-a', '--dns': '192.0.2.1', '--subnet': '192.0.2.0/24',
    '--label': 'probe=yes', '--env': 'PROBE=value', '--format': 'json', '--tty': 'true',
    '--log-level': 'info', '--blkio-weight-device': '/dev/probe:100',
    '--device-cgroup-rule': 'c 1:3 r', '--device-read-bps': '/dev/probe:1mb',
    '--device-write-bps': '/dev/probe:1mb', '--device-read-iops': '/dev/probe:10',
    '--device-write-iops': '/dev/probe:10', '--sysctl': 'net.ipv4.ip_forward=0',
    '--generic-resource': 'probe=1', '--generic-resource-add': 'probe=1', '--dns-add': '192.0.2.1',
    '--host': 'probe:192.0.2.1', '--host-add': 'probe:192.0.2.1', '--filter': 'label=probe', '--output': 'type=local,dest=out',
}


def checks(commands, cli, root):
    # The PEM flags read a file during parsing. Use only disposable test data.
    (root / 'input.pem').write_text('-----BEGIN TEST DATA-----\ncHJvYmU=\n-----END TEST DATA-----\n')
    results = {}
    for command, node in commands.items():
        for name, option in node['options'].items():
            kind = option.get('value_type')
            value = SAMPLES.get(name, VALUES.get(kind, 'probe')) if kind else 'true'
            if not command and name == '--host':
                value = f'unix://{root}/unused.sock'
            if kind == 'pem-file':
                value = 'input.pem'
            for spelling in filter(None, (name, option.get('short'))):
                key = f'{command or "docker"} {spelling}'
                started = time.monotonic()
                try:
                    result = cli(*command.split(), f'{spelling}={value}', STOP, '--help', option=True)
                except (TimeoutError, subprocess.TimeoutExpired):
                    row = {'status': 'timeout'}
                else:
                    accepted = result.returncode != 0 and REACHED_STOP.search(result.stdout)
                    row = {'exit': result.returncode,
                           'status': 'accepted' if accepted else 'inconclusive' if not result.returncode else 'rejected'}
                    if not accepted:
                        row['diagnostic'] = result.stdout[:300]
                row['elapsed_seconds'] = time.monotonic() - started
                results[key] = row
    return results
