"""Live checks for the four-service ChumMem Compose project on a private engine."""

import hashlib
import http.client
import json
import os
import shutil
import socket
import subprocess
import threading
import time
import urllib.request
from datetime import UTC, datetime
from pathlib import Path
from uuid import UUID, uuid4


def stage_source(project: Path, destination: Path, report):
    def git(*arguments):
        return subprocess.run(
            ['/usr/bin/git', '-C', project, *arguments], capture_output=True, check=True, timeout=12,
        ).stdout

    owned = set(git('ls-files', '-z', '--cached', '--others', '--exclude-standard').split(b'\0'))
    context_roots = {
        '.cargo', '.dockerignore', 'Cargo.lock', 'Cargo.toml', 'Dockerfile', 'Dockerfile.rust',
        'apps', 'docker-compose.yml', 'infra', 'package.json', 'packages', 'pnpm-lock.yaml',
        'pnpm-workspace.yaml', 'rust', 'tsconfig.base.json',
    }
    count = 0
    checksum = hashlib.sha256()
    for value in sorted(owned - {b''}):
        relative = Path(os.fsdecode(value))
        if relative.is_absolute() or relative.parts[0] not in context_roots or '..' in relative.parts or any(
            part.startswith('.env') or part in {'.git', '.ssh', '.npmrc', '.netrc', 'credentials', 'secrets'}
            for part in relative.parts
        ) or relative.suffix in {'.key', '.pem', '.p12'}:
            continue
        source = project / relative
        if not source.is_file() or source.is_symlink() or not source.resolve().is_relative_to(project):
            continue
        target = destination / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)
        with target.open('rb') as stream:
            checksum.update(value + b'\0' + hashlib.file_digest(stream, 'sha256').digest())
        count += 1
    report['chum_mem_source'] = {'git_head': git('rev-parse', 'HEAD').decode().strip(),
                                 'files': count, 'snapshot_sha256': checksum.hexdigest()}
    for required in ('docker-compose.yml', 'Dockerfile', 'Dockerfile.rust'):
        if not (destination / required).is_file():
            raise RuntimeError(f'ChumMem source snapshot missing {required}')


def build_fresh(project: Path, docker, report, services=None):
    command = ('compose', '--env-file', '/dev/null', '--project-name', 'chum-mem',
               '--file', project / 'docker-compose.yml')
    updates = {'POSTGRES_PASSWORD': 'isolated-build-placeholder',
               'DATABASE_URL': 'postgres://chum_mem:isolated-build-placeholder@postgres:5432/chum_mem'}
    manifest = docker('fresh-compose-images', *command, 'config', '--images', updates=updates).stdout
    images = sorted(set(manifest.splitlines()))
    if len(images) != 4:
        raise RuntimeError('expected four ChumMem service images before the build')
    for index, image in enumerate(images):
        result = docker(f'fresh-image-absent-{index}', 'image', 'inspect', image, checked=False)
        diagnostic = result.stderr.lower()
        if result.returncode == 0 or not any(
            text in diagnostic for text in ('no such image', 'image is not staged')
        ):
            raise RuntimeError(f'fresh ChumMem store did not prove {image} absent')
    report['chum_mem_expected_images'] = images
    requested = services or ('api', 'worker', 'web')
    if services:
        for name in requested:
            docker(f'fresh-build-{name}', *command, '--progress', 'plain', 'build', name,
                   updates=updates, timeout=265)
    else:
        docker('fresh-build-services', *command, '--progress', 'plain', 'build', *requested,
               updates=updates, timeout=265)
    for name in requested:
        result = docker(f'fresh-image-present-{name}', 'image', 'inspect', '--format', '{{.Id}}', f'chum-mem-{name}')
        image_id = result.stdout.strip()
        if len(image_id) != 71 or not image_id.startswith('sha256:'):
            raise RuntimeError(f'built ChumMem {name} image did not report a content digest')
        report.setdefault('chum_mem_built_images', {})[name] = image_id
    if not services:
        pull_dependencies(project, docker)


def restore_migration_directory_modes(source: Path, staged: Path):
    # The enclosing temporary checkout stays private. The mounted tree must
    # retain the traversal permissions that non-root PostgreSQL sees in source.
    for directory, _, _ in os.walk(staged):
        target = Path(directory)
        original = source / target.relative_to(staged)
        target.chmod(original.stat().st_mode & 0o777)


def pull_dependencies(project: Path, docker):
    docker('fresh-pull-dependencies', 'compose', '--env-file', '/dev/null',
           '--project-name', 'chum-mem', '--file', project / 'docker-compose.yml',
           'pull', '--ignore-buildable', timeout=100)


CODEX_IMPORT_PROMPT = 'ChumMem isolated Codex import fixture'


def import_codex_session(script: Path, root: Path, project_id: str, call, report):
    if not script.is_file() or script.is_symlink():
        raise RuntimeError('ChumMem source importer is missing')
    staged = root / 'import-sessions.ts'
    shutil.copyfile(script, staged)
    sessions = root / 'codex-sessions'
    sessions.mkdir(mode=0o700)
    timestamp = datetime.now(UTC).isoformat()
    external_id = str(uuid4())
    rows = [
        {'type': 'session_meta', 'timestamp': timestamp,
         'payload': {'id': external_id, 'timestamp': timestamp, 'originator': 'codex'}},
        {'type': 'response_item', 'timestamp': timestamp,
         'payload': {'type': 'message', 'role': 'user',
                     'content': [{'type': 'input_text', 'text': CODEX_IMPORT_PROMPT}]}},
    ]
    document = ''.join(json.dumps(row) + '\n' for row in rows)
    (sessions / 'rollout-fixture.jsonl').write_text(document)
    node = shutil.which('node')
    if not node:
        raise RuntimeError('Node is required to run the ChumMem source importer')
    result = call('import-codex-session', [
        node, staged, '--yes', '--roots', str(sessions), '--max-files', '1',
        '--project', project_id, '--server', 'http://127.0.0.1:63001',
    ], timeout=30)
    start = result.stdout.rfind('\n{\n  "summary":')
    if start < 0:
        raise AssertionError('Codex importer did not report its summary')
    stats = json.loads(result.stdout[start:])['summary']
    if (stats['sessionsImported'], stats['eventsImported'], stats['sessionsFailed']) != (1, 1, 0):
        raise AssertionError('Codex importer did not import the one expected fixture session')
    report['chum_mem_codex_import'] = {
        'importer_sha256': hashlib.sha256(staged.read_bytes()).hexdigest(),
        'fixture_sha256': hashlib.sha256(document.encode()).hexdigest(),
        'stats': stats,
    }
    return external_id


def exercise(project: Path, docker, report, *, probe_shell=None,
             capture_dashboard=None, import_codex=None, restart_runtime=None):
    command = (
        "compose",
        "--env-file",
        "/dev/null",
        "--project-name",
        "chum-mem",
        "--file",
        project / "docker-compose.yml",
    )
    # Use only disposable credentials for the newly provisioned database.
    password = uuid4().hex
    settings = {
        "POSTGRES_PASSWORD": password,
        "DATABASE_URL": f"postgres://chum_mem:{password}@postgres:5432/chum_mem",
    }
    observations = report["service_checks"] = {}

    def compose(label, *args, checked=True):
        return docker(label, *command, *args, updates=settings, checked=checked)

    def api(path, payload):
        data = json.dumps(payload).encode()
        request = urllib.request.Request(
            "http://127.0.0.1:63001" + path,
            data=data,
            headers={"Content-Type": "application/json"},
        )
        with urllib.request.urlopen(request, timeout=5) as response:
            return json.load(response)

    def memory_observation(label):
        result = compose(label, "exec", "-T", "postgres", "cat",
                         "/proc/vmstat", "/proc/pressure/memory", checked=False)
        lines = result.stdout.splitlines()
        report.setdefault("guest_memory_observations", {})[label] = {
            "elapsed_clock": "host_monotonic", "observed_ns": time.monotonic_ns(),
            "oom_kill": next((int(line.split()[1]) for line in lines
                              if line.startswith("oom_kill ")), None),
            "pressure": [line for line in lines if line.startswith(("some ", "full "))],
            "complete": result.returncode == 0,
        }

    # Observe readiness independently of Compose's progress labels and wait loop.
    stopped = threading.Event()
    origin = time.monotonic_ns()
    event_since = int(time.time())
    startup = report["startup_observations"] = {"clock": "host_monotonic", "readiness": {}, "health": []}
    endpoint = report["endpoint"].removeprefix("unix://")
    class Connection(http.client.HTTPConnection):
        def connect(self):
            self.sock = socket.socket(socket.AF_UNIX)
            self.sock.settimeout(self.timeout)
            self.sock.connect(endpoint)
    def inspect(path):
        client = Connection("localhost", timeout=0.2)
        try:
            client.request("GET", path)
            response = client.getresponse()
            return json.loads(response.read(1024 * 1024)) if response.status == 200 else None
        finally:
            client.close()
    def observe():
        prior = {}
        while not stopped.is_set():
            for label, url in [("api", "http://127.0.0.1:63001/ready"), ("web", "http://127.0.0.1:63000/")]:
                if label not in startup["readiness"]:
                    try:
                        with urllib.request.urlopen(url, timeout=0.2) as response:
                            if response.status == 200:
                                startup["readiness"][label] = time.monotonic_ns() - origin
                    except (OSError, ValueError):
                        pass
            try:
                for container in inspect("/containers/json?all=1") or []:
                    identity = container["Id"]
                    detail = inspect("/containers/" + identity + "/json") or {}
                    state = detail.get("State", {})
                    observed = (state.get("Status"), state.get("Health", {}).get("Status"), state.get("OOMKilled"))
                    if prior.get(identity) != observed and len(startup["health"]) < 4096:
                        startup["health"].append({"container_id": identity, "elapsed_ns": time.monotonic_ns()-origin,
                            "status":observed[0], "health":observed[1], "oom_killed":observed[2], "docker_started_at":state.get("StartedAt"),
                            "probes": [{k: probe.get(k) for k in ("Start", "End", "ExitCode")}
                                for probe in state.get("Health", {}).get("Log", [])[-5:]]})
                        prior[identity] = observed
            except (OSError, ValueError, http.client.HTTPException):
                pass
            stopped.wait(0.05)
    observer = threading.Thread(target=observe, name="chummem-startup-observer")
    observer.start()
    try:
        compose(
            "services-up",
            "up",
            "--detach",
            "--no-build",
            "--pull",
            "never",
            "--wait",
            "--wait-timeout",
            "60",
        )
        startup["compose_ready_ns"] = time.monotonic_ns() - origin
        stopped.set()
        observer.join(timeout=2)
        if observer.is_alive():
            raise RuntimeError("startup observer did not stop")
        # Docker event wall-clock timestamps remain separate from monotonic spans.
        client = Connection("localhost", timeout=1)
        try:
            client.request("GET", f"/events?since={event_since}&until={time.time() + 0.1:.9f}")
            response = client.getresponse()
            if response.status != 200:
                startup["events_unavailable"] = response.status
            else:
                records = response.read(1024 * 1024).splitlines()
                startup["events"] = [{key: event.get(key) for key in
                    ("Type", "Action", "id", "time", "timeNano")}
                    for event in (json.loads(line) for line in records[:4096])]
        except (OSError, ValueError, http.client.HTTPException) as error:
            startup["events_unavailable"] = type(error).__name__
        finally:
            client.close()
        for label, url in [
            ("ready", "http://127.0.0.1:63001/ready"),
            ("web", "http://127.0.0.1:63000/"),
        ]:
            with urllib.request.urlopen(url, timeout=5) as response:
                if response.status != 200 or not response.read(4096):
                    raise AssertionError(
                        f"{label} returned an empty or unsuccessful response"
                    )
            observations[label] = True

        memory_observation("memory-ready")
        psql = shutil.which("psql")
        if not psql:
            raise RuntimeError(
                "psql is required to verify the published PostgreSQL port"
            )

        def query(statement):
            return subprocess.run(
                [
                    psql,
                    "-X",
                    "-w",
                    "-h",
                    "127.0.0.1",
                    "-p",
                    "65432",
                    "-U",
                    "chum_mem",
                    "-d",
                    "chum_mem",
                    "-Atc",
                    statement,
                ],
                env={
                    "PATH": os.defpath,
                    "PGPASSWORD": password,
                    "PGCONNECT_TIMEOUT": "3",
                },
                capture_output=True,
                text=True,
                timeout=5,
                check=True,
            ).stdout.strip()

        if query("select extname from pg_extension where extname='vector'") != "vector":
            raise AssertionError(
                "pgvector is missing on the published PostgreSQL endpoint"
            )
        observations["postgres_port_and_extension"] = True
        init = urllib.request.Request(
            "http://127.0.0.1:63001/mcp",
            headers={"Content-Type": "application/json"},
            data=json.dumps(
                {
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {},
                        "clientInfo": {"name": "conjet-check", "version": "1"},
                    },
                }
            ).encode(),
        )
        with urllib.request.urlopen(init, timeout=5) as response:
            mcp_session = response.headers.get("mcp-session-id")
            if not mcp_session:
                raise AssertionError("MCP initialize did not return a session")
        observations["mcp_initialized"] = True
        project_id = str(
            UUID(
                api("/v1/projects/resolve", {"name": "conjet-network-test"})[
                    "projectId"
                ]
            )
        )
        external = str(uuid4())
        session = str(
            UUID(
                api(
                    "/v1/ingest/session/start",
                    {
                        "projectId": project_id,
                        "externalSessionId": external,
                        "provider": "codex",
                    },
                )["sessionId"]
            )
        )
        event = {
            "sessionId": session,
            "eventId": external,
            "idempotencyKey": external,
            "provider": "codex",
            "eventType": "prompt",
            "rawPayload": {},
            "eventTime": datetime.now(UTC).isoformat(),
            "payload": {
                "message": "Decision: exercise the Conjet integration fixture."
            },
        }
        inserted = api(
            "/v1/ingest/session/events", {"sessionId": session, "events": [event]}
        )
        if inserted.get("inserted") != 1:
            raise AssertionError("session event was not inserted")
        api(
            "/v1/ingest/session/end",
            {"sessionId": session, "summary": "Conjet integration fixture"},
        )
        observations["session_ingested"] = True

        deadline = time.monotonic() + 40
        while True:
            completed = query(
                f"select count(*) from worker_jobs where project_id='{project_id}' "
                "and completed_at is not null and last_error is null"
            )
            if int(completed) > 0:
                break
            if time.monotonic() >= deadline:
                raise AssertionError(
                    "worker did not complete a job for the test project"
                )
            time.sleep(1)
        observations["worker_completed_job"] = True
        base = "http://127.0.0.1:63000"

        def dashboard(path):
            with urllib.request.urlopen(base + path, timeout=5) as response:
                return json.load(response)

        def verify_session():
            sessions = dashboard("/api/dashboard/sessions")["sessions"]
            if not any(
                row["id"] == session and row["status"] == "completed"
                for row in sessions
            ):
                raise AssertionError("dashboard did not show the completed session")

        verify_session()
        if dashboard("/api/summary").get("totalSessions", 0) < 1:
            raise AssertionError("dashboard could not proxy the API summary")
        if dashboard("/api/dashboard/workers")["totals"]["completed"] < 1:
            raise AssertionError("dashboard could not see completed worker activity")
        shm = compose(
            "postgres-shm",
            "exec",
            "-T",
            "postgres",
            "df",
            "-B1",
            "--output=size",
            "/dev/shm",
        )
        if int(shm.stdout.strip().splitlines()[-1]) != 1 << 30:
            raise AssertionError(
                "PostgreSQL did not receive the configured 1 GiB shared memory"
            )
        observations["postgres_shm_bytes"] = 1 << 30
        headers = {
            "Content-Type": "application/json",
            "mcp-session-id": mcp_session,
            "x-chum-project-id": project_id,
        }
        body = {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "mem_search",
                "arguments": {
                    "query": "Conjet integration fixture",
                    "projectId": project_id,
                    "mode": "lexical",
                    "limit": 10,
                },
            },
        }
        request = urllib.request.Request(
            "http://127.0.0.1:63001/mcp",
            headers=headers,
            data=json.dumps(body).encode(),
        )
        with urllib.request.urlopen(request, timeout=5) as response:
            reply = json.load(response)
        result = reply["result"]
        if result.get("isError") or not result["structuredContent"]["hits"]:
            raise AssertionError("MCP search did not retrieve an ingested memory")
        observations["mcp_memory_retrieval"] = True
        content = "pub fn conjet_probe() -> u32 { 42 }"
        synced = api(
            "/api/knowledge/repository-sync",
            {
                "projectId": project_id,
                "files": [
                    {
                        "path": "src/conjet_probe.rs",
                        "content": content,
                        "hash": hashlib.sha256(content.encode()).hexdigest(),
                    }
                ],
            },
        )
        if synced["projectId"] != project_id or synced["stats"]["filesAdded"] != 1:
            raise AssertionError("repository sync did not import the supplied source")
        graph = dashboard(f"/api/graph?projectId={project_id}&layer=repository")
        if not graph["nodes"]:
            raise AssertionError("the dashboard returned an empty repository graph")
        context = api(
            "/api/context/build",
            {
                "provider": "codex",
                "projectId": project_id,
                "objective": "Conjet integration fixture",
                "maxTokenBudget": 1200,
            },
        )
        if not context.get("contextPack") or "tokenUsage" not in context:
            raise AssertionError("context compilation did not return a context pack")
        observations["repository_sync_graph_and_context"] = True
        observations["dashboard_database_and_api"] = True
        if probe_shell is not None:
            probe_shell(command, settings)
            observations["interactive_exec"] = True
        imported = import_codex(project_id) if import_codex is not None else None

        def verify_import():
            count = query(
                'select count(*) from public.sessions s join public.session_events e on e.session_id=s.id '
                f"where s.project_id='{project_id}' and s.external_session_id='{imported}' "
                "and s.provider='codex' and s.status='completed' and e.event_type='prompt' "
                f"and e.payload->>'message'='{CODEX_IMPORT_PROMPT}'"
            )
            if count != '1':
                raise AssertionError('PostgreSQL did not retain the imported Codex prompt')

        if imported is not None:
            verify_import()
            observations['codex_jsonl_import'] = True
        compose("services-stop", "down", "--timeout", "5")
        if restart_runtime is not None:
            restart_runtime()
            observations['native_vm_restarted'] = True
        compose(
            "services-recreate",
            "up",
            "--detach",
            "--no-build",
            "--pull",
            "never",
            "--wait",
            "--wait-timeout",
            "60",
        )
        verify_session()
        observations["session_survived_recreation"] = True
        memory_observation("memory-recreated")
        if imported is not None:
            verify_import()
            observations['codex_import_survived_recreation'] = True
        if capture_dashboard is not None:
            capture_dashboard()

    except Exception:
        compose("service-errors", "logs", "--no-color", "--tail", "60", checked=False)
        raise
    finally:
        stopped.set()
        observer.join(timeout=2)
        try:
            compose("service-state", "ps", "--all", checked=False)
        finally:
            compose("services-down", "down", "--volumes", "--timeout", "2")
        if observer.is_alive():
            raise RuntimeError("startup observer cleanup failed")
