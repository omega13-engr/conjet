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


def exercise(project: Path, docker, report):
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
        compose("services-stop", "down", "--timeout", "5")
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
