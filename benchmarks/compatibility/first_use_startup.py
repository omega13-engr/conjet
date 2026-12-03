"""Measure one genuinely fresh engine and its initialized-volume restarts.

The foreground caller must bound the entire fixture to 180 seconds, including
setup/teardown. Each cold sample needs a new VM disk, not just a fresh database.
"""

import hashlib
import http.client
import json
import os
import signal
import socket
import subprocess
import threading
import time
import urllib.request
from uuid import uuid4

from .run import remaining_case_timeout
from .startup_comparison import verify_owned
from .startup_observations import event_record, health_record
from .startup_resources import Sampler


def measure(engine, project, archive, warm_count, result=None, *, create_only=False, skip_load=False, cache_state="cold"):
    verify_owned([engine])
    result = {} if result is None else result
    result.update({"engine": engine["name"], "samples": [], "passed": False})
    password = uuid4().hex
    env = {
        "PATH": "/opt/homebrew/bin:/usr/bin:/bin",
        "HOME": str(engine["config"]),
        "POSTGRES_PASSWORD": password,
        "DATABASE_URL": f"postgres://chum_mem:{password}@postgres:5432/chum_mem",
    }
    base = [
        "/opt/homebrew/bin/docker",
        "--config",
        str(engine["config"]),
        "--host",
        "unix://" + str(engine["endpoint"]),
    ]
    compose = [
        "compose",
        "--env-file",
        "/dev/null",
        "--project-name",
        "chum-mem",
        "--file",
        str(project / "docker-compose.yml"),
    ]

    def command(args, checked=True, endpoint=None):
        with subprocess.Popen(
            [*(base if endpoint is None else [*base[:-1], "unix://" + str(endpoint)]), *map(str, args)],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        ) as proc:
            try:
                out, err = proc.communicate(timeout=remaining_case_timeout(110))
            except BaseException:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                proc.wait(timeout=remaining_case_timeout(2))
                raise
        if checked and proc.returncode:
            raise RuntimeError(
                f"{engine['name']} {args[0]} failed: "
                + err[-1500:].replace(password, "[redacted]")
            )
        return proc.returncode, out

    def resources():
        class Connection(http.client.HTTPConnection):
            def connect(self):
                self.sock = socket.socket(socket.AF_UNIX)
                self.sock.settimeout(1)
                self.sock.connect(str(engine["endpoint"]))

        client = Connection("localhost", timeout=1)
        try:
            client.request("GET", "/kiri/resources")
            response = client.getresponse()
            if response.status != 200:
                raise RuntimeError("Kiri resource identity unavailable")
            data = json.loads(response.read(16384))
            if data["running_cpus"] != 2 or data["running_memory_mib"] != 4096:
                raise RuntimeError(
                    "Kiri running capacity differs from requested comparison"
                )
            return data
        finally:
            client.close()

    resources_sampler = Sampler(engine.get('resource_pid', engine['peer_pid']), result,
                                vm_baseline=engine.get('vm_baseline'), native_probe=engine.get('native_memory_probe'))
    try:
        start = time.monotonic()
        if not skip_load:
            command(["load", "-i", archive])
        result["image_load_seconds"] = 0 if skip_load else time.monotonic() - start
        result["image_load_skipped"] = skip_load
        result["compose_version"] = command(["compose", "version"])[1].strip()
        result["docker_version"] = command(["version", "--format", "{{json .Client}}"])[
            1
        ].strip()
        names = [
            "pgvector/pgvector:pg18",
            "chum-mem-api:latest",
            "chum-mem-worker:latest",
            "chum-mem-web:latest",
        ]
        images = json.loads(command(["image", "inspect", *names])[1])
        result["images"] = [
            {"id": image["Id"], "architecture": image["Architecture"]}
            for image in images
        ]
        if any(image["architecture"] != "arm64" for image in result["images"]):
            raise RuntimeError("non-ARM64 image in comparison")
        if create_only:
            from .create_observer import Observer
            result['measurement'] = 'creation-only'
            result['cache_state'] = cache_state
            result['client_clock'] = 'observer monotonic, independent from daemon/guest origins'
            result['client_latency_scope'] = 'upstream Docker HTTP client connect/request through complete response read; Compose buffering remains in CLI duration'
            row = {'scenario': cache_state + '-create', 'index': 0, 'load_before': os.getloadavg()}
            result['samples'].append(row)
            since = time.time()
            try:
                with Observer(engine['endpoint'], time.monotonic() + remaining_case_timeout(110)) as observer:
                    origin = time.monotonic_ns()
                    command(compose + ['create', '--no-build', '--pull', 'never'], endpoint=observer.path)
                    row['create_seconds'] = (time.monotonic_ns() - origin) / 1e9
                    ids = command(compose + ['ps', '--all', '--quiet'])[1].split()
                    states = json.loads(command(['inspect', *ids])[1])
                    if (len(ids) != 4 or len(states) != 4
                            or any(state['State']['Status'] != 'created' or state['State']['Running']
                                   or state['State'].get('OOMKilled') for state in states)):
                        raise AssertionError('create-only containers were not all stopped/created')
                    row['created'] = [{'container_id': state['Id'], 'image': state['Image'],
                                       'status': state['State']['Status'], 'running': state['State']['Running']}
                                      for state in states]
                    row['client_requests'] = observer.checked_requests(ids)
                _, events = command(['events', '--since', f'{since:.9f}', '--until', f'{time.time():.9f}',
                                     '--format', '{{json .}}'])
                parsed = [event_record(json.loads(line)) for line in events.splitlines()]
                if len(parsed) > 4096 or any(event.get('Action') in ('start', 'exec_start') for event in parsed):
                    raise AssertionError('unexpected start event or truncated creation events')
                row['events'] = parsed
                if {event['id'] for event in parsed if event.get('Action') == 'create' and event.get('Type') == 'container'} != set(ids):
                    raise AssertionError('creation events are incomplete')
                row['passed'] = True
            finally:
                command(compose + ['down', '--timeout', '2'])
                row['cleanup'] = not command(compose + ['ps', '--all', '--quiet'])[1].strip()
                if not row['cleanup']:
                    raise RuntimeError('created containers remain')
            result['load_to_created_seconds'] = result['image_load_seconds'] + row['create_seconds']
            result['passed'] = True
            return result
        for index in range(warm_count + 1):
            row = {
                "scenario": "first-use" if index == 0 else "warm",
                "index": index,
                "readiness_ns": {},
                "load_before": os.getloadavg(),
            }
            result["samples"].append(row)
            for port in (63000, 63001, 65432):
                with socket.socket() as probe:
                    probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                    probe.bind(("127.0.0.1", port))
            event_since = time.time()
            origin = time.monotonic_ns()
            stopped = threading.Event()

            def observe(stopped=stopped, row=row, origin=origin):
                while not stopped.is_set():
                    for name, url in [
                        ("api", "http://127.0.0.1:63001/ready"),
                        ("web", "http://127.0.0.1:63000/"),
                    ]:
                        if name in row["readiness_ns"]:
                            continue
                        try:
                            with urllib.request.urlopen(url, timeout=0.2) as response:
                                if response.status == 200:
                                    row["readiness_ns"][name] = (
                                        time.monotonic_ns() - origin
                                    )
                        except (OSError, ValueError, http.client.HTTPException):
                            pass
                    stopped.wait(0.05)

            observer = threading.Thread(target=observe, name="first-use-readiness")
            observer.start()
            try:
                command(compose + ["create", "--no-build", "--pull", "never"])
                row["create_seconds"] = (time.monotonic_ns() - origin) / 1e9
                command(
                    compose
                    + [
                        "up",
                        "--detach",
                        "--no-build",
                        "--pull",
                        "never",
                        "--wait",
                        "--wait-timeout",
                        "90",
                    ]
                )
                row["compose_seconds"] = (time.monotonic_ns() - origin) / 1e9
                for name, url in [
                    ("api", "http://127.0.0.1:63001/ready"),
                    ("web", "http://127.0.0.1:63000/"),
                ]:
                    ready_deadline = time.monotonic() + remaining_case_timeout(2)
                    while True:
                        try:
                            with urllib.request.urlopen(
                                url,
                                timeout=max(
                                    0.001, min(0.2, ready_deadline - time.monotonic())
                                ),
                            ) as response:
                                if response.status != 200:
                                    raise AssertionError(name + " not ready")
                            break
                        except (OSError, http.client.HTTPException):
                            if time.monotonic() >= ready_deadline:
                                raise
                            time.sleep(min(0.05, ready_deadline - time.monotonic()))
                    row["readiness_ns"].setdefault(name, time.monotonic_ns() - origin)
                row["verified_ready_seconds"] = (time.monotonic_ns() - origin) / 1e9
                ids = command(compose + ["ps", "--all", "--quiet"])[1].split()
                states = json.loads(command(["inspect", *ids])[1])
                row["health"] = [{"container_id": state["Id"], **health_record(state)} for state in states]
                _, events = command(["events", "--since", f"{event_since:.9f}",
                                     "--until", f"{time.time():.9f}", "--format", "{{json .}}"])
                row["events"] = [event_record(json.loads(line)) for line in events.splitlines()[:4096]]
                row["oom_killed"] = [
                    state["State"].get("OOMKilled") for state in states
                ]
                if len(ids) != 4 or any(row["oom_killed"]):
                    raise AssertionError("unexpected stack state or OOM")
                if engine["name"] == "kiri":
                    row["resources"] = resources()
                _, memory = command(
                    compose
                    + [
                        "exec",
                        "-T",
                        "postgres",
                        "cat",
                        "/proc/vmstat",
                        "/proc/pressure/memory",
                    ],
                    checked=False,
                )
                row["memory"] = [
                    line
                    for line in memory.splitlines()
                    if line.startswith(("oom_kill ", "some ", "full "))
                ]
                row["passed"] = True
            finally:
                stopped.set()
                observer.join(timeout=remaining_case_timeout(2))
                command(compose + ["down", "--timeout", "2"])
                row["cleanup"] = (
                    not observer.is_alive()
                    and not command(compose + ["ps", "--all", "--quiet"])[1].strip()
                )
                if not row["cleanup"]:
                    raise RuntimeError("startup observer or containers remain")
                row["total_seconds"] = (time.monotonic_ns() - origin) / 1e9
                print(
                    engine["name"],
                    row["scenario"],
                    index,
                    row.get("compose_seconds"),
                    flush=True,
                )
        folder = project / "infra/migrations"
        entry = next(path for path in sorted(folder.iterdir()) if path.is_file())
        _, actual = command(
            [
                "run",
                "--rm",
                "--pull",
                "never",
                "--network",
                "none",
                "--entrypoint",
                "/usr/bin/sha256sum",
                "--mount",
                f"type=bind,source={folder},target=/migrations,readonly",
                names[0],
                "/migrations/" + entry.name,
            ]
        )
        result["host_bind_verified"] = (
            actual.split()[0] == hashlib.sha256(entry.read_bytes()).hexdigest()
        )
        if not result["host_bind_verified"]:
            raise AssertionError("host bind content differs")
        result["load_to_ready_seconds"] = (
            result["image_load_seconds"] + result["samples"][0]["compose_seconds"]
        )
        result["passed"] = True
    finally:
        try:
            command(compose + ["down", "--volumes", "--timeout", "2"])
        finally:
            resources_sampler.close()
    return result
