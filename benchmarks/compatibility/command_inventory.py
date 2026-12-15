"""Audit installed Docker commands or compare pinned clients with the Docker CLI reference."""

import argparse
import hashlib
import json
import os
import re
import time
from collections import Counter
from html.parser import HTMLParser
from pathlib import Path
from tempfile import TemporaryDirectory

if __package__:
    from .cli_options import checks as option_checks
    from .identity import SCRATCH, sha256
    from .run import CaseSession, compare, preparation_deadline, selection
else:
    from cli_options import checks as option_checks
    from identity import SCRATCH, sha256
    from run import CaseSession, compare, preparation_deadline, selection

HERE = Path(__file__).resolve().parent
REFERENCE = 'https://docs.docker.com/reference/cli/docker/'
CLIENTS = {
    'docker': ('/opt/homebrew/bin/docker', ('--version',), '29.10.1',
               'cb59cf76741a247388e6a84f8defa5054c12dcd5e05d84a3ed8638dac2f34077'),
    'compose': ('/opt/homebrew/lib/docker/cli-plugins/docker-compose', ('compose', 'version'), '5.8.1',
                'ef7a33cebc1cc798a9d56d941ad4ba603499051df1bbc2f460aef3b6f3c9f559'),
    'buildx': ('/opt/homebrew/lib/docker/cli-plugins/docker-buildx', ('buildx', 'version'), '0.39.1',
               '32208f721e053f3cf56741e16c585019f9281e4a1cda9bbbeaee35a32fb0d28f'),
}
# Docker routes these legacy entry points through the Buildx plugin.
FORWARDED_ALIASES = {'bake': 'buildx bake', 'builder': 'buildx', 'builder prune': 'buildx prune'}
SECTION = re.compile(r'^([A-Z][^:]*):$')
COMMAND = re.compile(r'^  ([a-z][a-z0-9-]*)(\*)?\s{2,}\S')
OPTION = re.compile(r'^\s+(?:(-[\w?]),\s+)?(--[\w-]+)(?: ([^\s]+))? {2,}(.*)$')
USAGE = re.compile(r'^\s*(?:Usage:\s*)?docker((?: [a-z][a-z0-9-]*)*)(?: |$)')
REFERENCE_PATH = re.compile(r'^/reference/cli/docker/((?:[a-z0-9-]+/)+)$')


class ReferenceLinks(HTMLParser):
    def __init__(self, html):
        super().__init__()
        self.commands = set()
        self.feed(html)

    def handle_starttag(self, tag, attrs):
        if tag == 'a':
            href = dict(attrs).get('href', '')
            path = REFERENCE_PATH.fullmatch(href or '')
            if path:
                self.commands.add(path[1].rstrip('/').replace('/', ' '))


def parse_help(help_text):
    commands = {}
    options = {}
    aliases = set()
    section = None
    last = None
    for line in help_text.splitlines():
        if match := SECTION.fullmatch(line):
            section = match[1]
            last = None
        elif not line:
            last = None
        elif section and section.endswith('Commands'):
            if match := COMMAND.match(line):
                commands[match[1]] = bool(match[2])
        elif section == 'Aliases':
            for alias in line.strip().split(','):
                alias = alias.strip()
                if alias.startswith('docker '):
                    aliases.add(alias.removeprefix('docker '))
        elif section and section.endswith(('Options', 'Flags')):
            if match := OPTION.match(line):
                short, long, value, description = match.groups()
                last = {'help': description}
                if short:
                    last['short'] = short
                if value:
                    last['value_type'] = value
                options[long] = last
            elif last is not None and line.startswith('    '):
                last['help'] += ' ' + line.strip()
    return commands, sorted(aliases), options


def help_gaps(commands):
    families = Counter()
    reasons = Counter()
    for key, row in commands.items():
        if row['status'] == 'available':
            continue
        families[key.partition(' ')[0] or 'docker'] += 1
        usage = row['canonical_usage']
        if row['help_exit']:
            reasons['nonzero exit'] += 1
        elif usage is None:
            reasons['missing usage'] += 1
        elif not usage and key:
            reasons['root help'] += 1
        elif key.startswith(usage + ' '):
            reasons['parent help'] += 1
        else:
            reasons['unexpected usage'] += 1
    return {'by_family': dict(families.most_common()), 'by_reason': dict(reasons.most_common())}


def missing_frozen_options(frozen, commands):
    # A short spelling reassigned to a different flag no longer meets its original contract.
    missing = []
    for key, row in frozen.items():
        current = commands[key]['options']
        for name, option in row['options'].items():
            if name not in current:
                missing.append(f'{key or "docker"} {name}')
            short = option.get('short')
            if short and current.get(name, {}).get('short') != short:
                missing.append(f'{key or "docker"} {short} ({name})')
    return sorted(missing)


def optional_plugins(paths):
    """Only opt in to named, trusted executables for absent top-level commands."""
    if not paths:
        return {}
    frozen = json.loads((HERE / 'command-inventory.json').read_text())['commands']
    plugins = {}
    for path in paths:
        name = path.name.removeprefix('docker-')
        if (not re.fullmatch(r'docker-[a-z][a-z0-9]*', path.name)
                or frozen.get(name, {}).get('status') != 'help unavailable'):
            raise ValueError(f'expected an unavailable top-level docker-NAME plugin, got {path.name}')
        if name in plugins:
            raise ValueError(f'duplicate plugin {name}')
        binary = path.resolve(strict=True)
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise ValueError(f'expected an executable plugin file for {name}')
        plugins[name] = binary
    return plugins


def collect(root, html=None, *, probe_options=False, extra_plugins=None):
    config = root / 'config'
    plugins = config / 'cli-plugins'
    plugins.mkdir(parents=True)
    docker = CLIENTS['docker'][0]
    for name, (path, _, _, digest) in CLIENTS.items():
        if html is not None and sha256(Path(path)) != digest:
            raise ValueError(f'{name} client does not match the frozen SHA-256')
        if name != 'docker':
            (plugins / ('docker-' + name)).symlink_to(path)
    extra_plugins = extra_plugins or {}
    for name, binary in extra_plugins.items():
        (plugins / ('docker-' + name)).symlink_to(binary)
    env = {'HOME': str(root), 'DOCKER_CONFIG': str(config), 'TMPDIR': str(root),
           'PATH': '/usr/bin:/bin', 'LANG': 'C', 'TERM': 'dumb', 'BUILDX_EXPERIMENTAL': '1'}
    session = CaseSession(None)
    checks = {}

    def cli(*args, option=False):
        start = time.monotonic()
        endpoint = f'unix://{root}/unused.sock'
        # Docker rejects a second --host and combinations of --context and --host.
        selector = [] if option else ['--host', endpoint]
        with preparation_deadline(15, 2, started=start):
            result = session.run_host([docker, *selector, *args], cwd=root,
                                      env={**env, 'DOCKER_HOST': endpoint} if option else env,
                                      text=True, timeout=10)
        result.stdout += result.stderr
        if not option:
            checks[' '.join(args)] = {'elapsed_seconds': time.monotonic() - start,
                                      'exit': result.returncode}
        return result

    versions = {}
    for name, (path, arguments, version, digest) in CLIENTS.items():
        result = cli(*arguments)
        if result.returncode or (html is not None and not re.search(rf'\bv?{re.escape(version)}\b', result.stdout)):
            raise ValueError(f'unexpected {name} version response: {result.stdout.strip()}')
        versions[name] = {'version': version if html is not None else result.stdout.strip(),
                          'sha256': sha256(Path(path)) if html is None else digest, 'reported': result.stdout.strip()}

    rows = {}
    if html is None:
        frozen = json.loads((HERE / 'command-inventory.json').read_text())['commands']
        documented = {key for key, node in frozen.items() if node['documented']}
    else:
        documented = ReferenceLinks(html).commands
    if not {'container exec', 'compose exec', 'buildx build'} <= documented:
        raise ValueError('Docker CLI reference is missing expected commands')
    pending = {'', 'system dial-stdio', *documented}
    if html is None:
        pending.update(frozen)
    while pending:
        key = min(pending)
        pending.remove(key)
        if key in rows:
            continue
        result = cli(*key.split(), '--help')
        sanitized = result.stdout.replace(str(root), '<scratch>')
        commands, aliases, options = parse_help(sanitized)
        usage = next((match[1].strip() for line in sanitized.splitlines()
                      if (match := USAGE.match(line))), None)
        # Cobra may return success and the parent's help for arbitrary suffixes.
        available = (result.returncode == 0 and usage is not None
                     and (key == usage or key in aliases or FORWARDED_ALIASES.get(key) == usage))
        if available and usage != key:
            aliases = sorted(set(aliases) | {key, usage})
        rows[key] = {'canonical_usage': usage,
                     'advertised_children': sorted(commands) if available else [],
                     'aliases': aliases if available else [],
                     'options': options if available else {},
                     'documented': key in documented, 'help_exit': result.returncode,
                     'status': 'available' if available else 'help unavailable'}
        if available:
            pending.update(f'{key} {child}'.strip() for child, plugin in commands.items()
                           if key == usage and (not plugin or child in CLIENTS or child in extra_plugins))
            pending.update(aliases)
    if html is None:
        inventory = {'clients': versions, 'commands': dict(sorted(rows.items())), 'help_checks': checks,
                     'help_gaps': help_gaps(rows), 'missing_frozen_options': missing_frozen_options(frozen, rows)}
        if extra_plugins:
            inventory['optional_plugins'] = {name: sha256(path) for name, path in extra_plugins.items()}
        if probe_options:
            inventory['option_checks'] = option_checks(rows, cli, root)
        return inventory
    return {
        'clients': versions,
        'reference': {'url': REFERENCE, 'commands_sha256': hashlib.sha256(
            '\n'.join(sorted(documented)).encode()).hexdigest()},
        'settings': {'BUILDX_EXPERIMENTAL': '1'},
        'commands': dict(sorted(rows.items())),
    }


def coverage(commands, mapping, case_ids, runtime=None):
    runtime = runtime or {}
    contracts = {}
    for command, node in commands.items():
        name = command or 'docker'
        available = node['status'] == 'available'
        if not available or not node['advertised_children']:
            contracts[name] = available
        for flag in node['options']:
            contracts[f'{name} {flag}'] = available
    if extra := mapping.keys() - contracts.keys():
        raise ValueError(f'coverage points outside the frozen help: {sorted(extra)}')
    rows = {}
    for key, available in contracts.items():
        row = mapping.get(key)
        if row is not None:
            if (not available or set(row) != {'case', 'owner', 'prerequisite', 'assertion'}
                    or row['case'] not in case_ids or not all(
                        isinstance(value, str) and value.strip() for value in row.values())):
                raise ValueError(f'invalid behavioral mapping for {key}')
            result = runtime.get(row['case'], {'status': 'untested', 'latest_receipt': None})
            rows[key] = {**row, **result}
        else:
            rows[key] = {'status': 'unmapped' if available else 'blocked', 'latest_receipt': None}
    return rows


def package_artifacts(app):
    core = app / 'Contents/Resources/ConjetTools/ConjetCoreVMM'
    return {
        'app': sha256(app / 'Contents/MacOS/Conjet'),
        'engine': sha256(core / 'Conjet Core'),
        'guest': sha256(core / 'conjet-launchd-linux-arm64'),
        'kernel': sha256(core / 'NativeCore/Image'),
    }


def verify_comparison(file, artifacts):
    if file != file.resolve() or not file.is_relative_to(SCRATCH):
        raise ValueError('use canonical ExternalSSD comparison paths')
    receipt = json.loads(file.read_text())
    if 'error' in receipt:
        raise ValueError(f"comparison failed before verification: {receipt['error']}")
    lanes = {}
    for name in ('candidate', 'reference'):
        source = receipt['receipts'][name]
        path = Path(source['path'])
        if path != path.resolve() or not path.is_relative_to(SCRATCH):
            raise ValueError('use canonical ExternalSSD launcher receipt paths')
        raw = path.read_bytes()
        if hashlib.sha256(raw).hexdigest() != source['sha256']:
            raise ValueError(f'launcher receipt hash changed: {path}')
        lanes[name] = json.loads(raw)
    verified = compare(receipt['profile'], **lanes)
    if verified['artifacts']['candidate'] != artifacts:
        raise ValueError(f'comparison belongs to a different optimized app: {file}')
    return verified


def runtime_results(app, receipts):
    artifacts = package_artifacts(app)
    results = {}
    for file in receipts:
        verified = verify_comparison(file, artifacts)
        for case, row in verified['cases'].items():
            result = {'status': 'passed' if row['passed'] else 'failed',
                      'latest_receipt': str(file)}
            observations = [row[lane].get('observation') for lane in ('candidate', 'reference')]
            if all(isinstance(observation, dict) for observation in observations):
                left, right = (observation.get('engine_api_version') for observation in observations)
                if isinstance(left, str) and left and left == right:
                    result['engine_api_version'] = left
            results[case] = result
    return artifacts, results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--reference-html', type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--write', type=Path, help='write a new inventory snapshot')
    mode.add_argument('--check', action='store_true', help='compare with the checked-in snapshot')
    mode.add_argument('--local-audit', type=Path, metavar='RECEIPT',
                      help='probe installed CLI, Compose and Buildx help and report behavioral coverage gaps')
    mode.add_argument('--check-coverage', type=Path, metavar='RECEIPT',
                      help='report mappings and fail while any discovered contract is unmapped or blocked')
    parser.add_argument('--app', type=Path, help='staged app for local smoke cases or verified comparison receipts')
    parser.add_argument('--comparison', type=Path, action='append', default=[],
                        help='include a verified comparison receipt, in observation order')
    args = parser.parse_args()
    if args.local_audit and args.app and not __package__:
        parser.error('use PYTHONPATH=benchmarks python3 -B -m compatibility.command_inventory for live checks')
    if (args.comparison or (args.app and not args.local_audit)) and not args.check_coverage:
        parser.error('runtime receipts require --check-coverage')
    if (args.comparison and args.app is None) or (
        args.app and (args.app.resolve() != args.app or not args.app.is_relative_to(SCRATCH))
    ):
        parser.error('runtime receipts require a canonical ExternalSSD app path')
    if args.check_coverage or args.local_audit:
        evidence = args.check_coverage or args.local_audit
        if evidence.exists() or evidence.resolve() != evidence or not evidence.is_relative_to(SCRATCH):
            parser.error('write mapping evidence under ExternalSSD scratch')
        commands = json.loads((HERE / 'command-inventory.json').read_text())
        if args.local_audit:
            with TemporaryDirectory(dir=SCRATCH, prefix='cli-audit-') as scratch:
                commands = collect(Path(scratch))
        mapping = json.loads((HERE / 'command-coverage.json').read_text())
        artifacts, runtime = None, {}
        if args.app and not args.local_audit:
            try:
                artifacts, runtime = runtime_results(args.app, args.comparison)
            except (ValueError, OSError, KeyError) as error:
                parser.error(str(error))
        ids = {case['id'] for case in selection('all')}
        details = {}
        if args.local_audit:
            available = coverage(commands['commands'], {}, ids)
            missing = sorted(key for key in mapping if key not in available or available[key]['status'] == 'blocked')
            mapping = {key: row for key, row in mapping.items() if key not in missing}
            details = {'missing_mappings': missing, 'help_checks': commands['help_checks'],
                       'commands': commands['commands']}
            if args.app:
                from .cli_smoke import run
                artifacts = package_artifacts(args.app)
                details['smoke'] = run(args.app, CLIENTS)
        rows = coverage(commands['commands'], mapping, ids, runtime)
        counts = {status: sum(row['status'] == status for row in rows.values())
                  for status in ('unmapped', 'blocked', 'untested', 'failed', 'passed')}
        with evidence.open('x') as stream:
            json.dump({'inventory': commands['clients'], 'candidate_artifacts': artifacts,
                       'counts': counts, 'rows': rows, **details}, stream, indent=2)
            stream.write('\n')
        print(json.dumps(counts))
        incomplete = counts['unmapped'] or counts['blocked']
        if args.local_audit:
            incomplete = incomplete or details['missing_mappings'] or counts['untested']
        for case, result in details.get('smoke', {}).items():
            print(case, result['passed'], result.get('error', ''))
            incomplete = incomplete or not result['passed']
        if args.app:
            incomplete = incomplete or counts['untested'] or counts['failed']
        return int(bool(incomplete))
    if args.reference_html is None:
        parser.error('--reference-html is required when collecting help')
    with TemporaryDirectory(dir=SCRATCH, prefix='cli-inventory-') as scratch:
        payload = collect(Path(scratch), args.reference_html.read_text())
    encoded = json.dumps(payload, sort_keys=True, indent=2) + '\n'
    if args.check:
        if (HERE / 'command-inventory.json').read_text() != encoded:
            parser.error('discovered CLI inventory differs from the frozen snapshot')
        rows = payload['commands']
        print(f'Frozen help matches for {len(rows)} command paths. Behavioral coverage is tracked separately.')
    else:
        with args.write.open('x') as stream:
            stream.write(encoded)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
