"""Matched startup samples against already-owned, isolated engine fixtures.

Fixture boot and image load are separate from these measurements. Each case,
including teardown, is bounded by 180 seconds. Never pass a production endpoint.
"""

import hashlib
import json
import os
import signal
import socket
import subprocess
import threading
import time
import urllib.request
from pathlib import Path
from uuid import uuid4

from .run import preparation_deadline, remaining_case_timeout


def verify_owned(engines):
    """Require fixture peer identities and scratch sockets before any mutation."""
    scratch = Path("/Volumes/ExternalSSD/dev_workspace/tmp").resolve(strict=True)
    for engine in engines:
        endpoint = Path(engine["endpoint"])
        if not endpoint.resolve(strict=True).is_relative_to(scratch):
            raise ValueError("comparison endpoint is outside isolated scratch")
        if endpoint.stat().st_uid != os.getuid():
            raise ValueError("comparison endpoint is not owned by this user")
        with socket.socket(socket.AF_UNIX) as connection:
            connection.settimeout(1)
            connection.connect(str(endpoint))
            if (
                connection.getsockopt(0, 2) != engine["peer_pid"]
            ):  # Darwin LOCAL_PEERPID
                raise ValueError("comparison endpoint peer changed")


def compare(engines, project, archive, output):
    verify_owned(engines)
    results = {"samples": [], "fixtures": {}, "passed": False}
    password = uuid4().hex
    environment = {
        "PATH": "/opt/homebrew/bin:/usr/bin:/bin",
        "HOME": str(output.parent),
        "POSTGRES_PASSWORD": password,
        "DATABASE_URL": f"postgres://chum_mem:{password}@postgres:5432/chum_mem",
    }
    compose = [
        "compose",
        "--env-file",
        "/dev/null",
        "--project-name",
        "chum-mem",
        "--file",
        str(project / "docker-compose.yml"),
    ]

    def command(engine, args, checked=True):
        argv = [
            "/opt/homebrew/bin/docker",
            "--config",
            str(engine["config"]),
            "--host",
            "unix://" + str(engine["endpoint"]),
            *map(str, args),
        ]
        with subprocess.Popen(
            argv,
            env=environment,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        ) as process:
            try:
                stdout, stderr = process.communicate(
                    timeout=remaining_case_timeout(130)
                )
            except BaseException:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=remaining_case_timeout(3))
                raise
        if checked and process.returncode:
            # Do not include commands, interpolated environment, or application logs.
            raise RuntimeError(
                f"{engine['name']} {args[0]} exited {process.returncode}: "
                + stderr[-2000:].replace(password, "[redacted]")
            )
        return process.returncode, stdout

    def sample(engine, scenario, index):
        row = {
            "engine": engine["name"],
            "scenario": scenario,
            "index": index,
            "passed": False,
            "readiness_ns": {},
            "health": [],
            "load_before": os.getloadavg(),
        }
        results["samples"].append(row)
        stopped = threading.Event()
        origin = time.monotonic_ns()

        def observe():
            while not stopped.is_set():
                for label, url in [
                    ("api", "http://127.0.0.1:63001/ready"),
                    ("web", "http://127.0.0.1:63000/"),
                ]:
                    if label in row["readiness_ns"]:
                        continue
                    try:
                        with urllib.request.urlopen(url, timeout=0.2) as response:
                            if response.status == 200:
                                row["readiness_ns"][label] = (
                                    time.monotonic_ns() - origin
                                )
                    except (OSError, ValueError):
                        pass
                stopped.wait(0.05)

        observer = threading.Thread(target=observe, name="startup-readiness")
        with preparation_deadline(180, cleanup_reserve=30):
            try:
                # No previous engine may still own the published ports.
                for port in (63000, 63001, 65432):
                    with socket.socket() as probe:
                        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                        probe.bind(("127.0.0.1", port))
                observer.start()
                then = time.monotonic()
                command(engine, compose + ["create", "--no-build", "--pull", "never"])
                row["create_seconds"] = time.monotonic() - then
                then = time.monotonic()
                command(
                    engine,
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
                    ],
                )
                row["start_to_compose_seconds"] = time.monotonic() - then
                row["compose_ready_seconds"] = (time.monotonic_ns() - origin) / 1e9
                # A final independent observation covers very fast successful startups.
                for label, url in [
                    ("api", "http://127.0.0.1:63001/ready"),
                    ("web", "http://127.0.0.1:63000/"),
                ]:
                    with urllib.request.urlopen(
                        url, timeout=remaining_case_timeout(2)
                    ) as response:
                        if response.status != 200:
                            raise AssertionError(label + " not ready")
                    row["readiness_ns"].setdefault(label, time.monotonic_ns() - origin)
                ids = command(engine, compose + ["ps", "--all", "--quiet"])[1].split()
                details = json.loads(command(engine, ["inspect", *ids])[1])
                row["health"] = [
                    {
                        "id": d["Id"],
                        "status": d["State"].get("Status"),
                        "health": d["State"].get("Health", {}).get("Status"),
                        "oom_killed": d["State"].get("OOMKilled"),
                        "docker_started_at": d["State"].get("StartedAt"),
                    }
                    for d in details
                ]
                row["passed"] = len(ids) == 4 and not any(
                    d["oom_killed"] for d in row["health"]
                )
            except (
                OSError,
                ValueError,
                RuntimeError,
                AssertionError,
                subprocess.SubprocessError,
            ) as error:
                row["error"] = str(error)
            finally:
                stopped.set()
                if observer.ident is not None:
                    observer.join(timeout=remaining_case_timeout(2))
                command(
                    engine,
                    compose
                    + [
                        "down",
                        "--timeout",
                        "2",
                        *(["--volumes"] if scenario == "cold" else []),
                    ],
                )
                row["cleanup"] = (
                    not command(engine, compose + ["ps", "--all", "--quiet"])[1].strip()
                    and not observer.is_alive()
                )
                row["total_seconds"] = (time.monotonic_ns() - origin) / 1e9
                row["load_after"] = os.getloadavg()
                row["passed"] &= row["cleanup"]
                output.write_text(json.dumps(results, indent=2) + "\n")
                print(
                    engine["name"],
                    scenario,
                    index,
                    row.get("compose_ready_seconds"),
                    row["passed"],
                    flush=True,
                )

    try:
        for engine in engines:
            with preparation_deadline(180, cleanup_reserve=30):
                command(engine, ["load", "-i", archive])
                _, raw = command(
                    engine,
                    [
                        "image",
                        "inspect",
                        "pgvector/pgvector:pg18",
                        "chum-mem-api:latest",
                        "chum-mem-worker:latest",
                        "chum-mem-web:latest",
                    ],
                )
                images = [
                    {"id": d["Id"], "architecture": d["Architecture"]}
                    for d in json.loads(raw)
                ]
                if any(d["architecture"] != "arm64" for d in images):
                    raise AssertionError("expected pinned ARM64 images")
                results["fixtures"][engine["name"]] = {
                    "images": images,
                    "info": json.loads(
                        command(engine, ["info", "--format", "{{json .}}"])[1]
                    ),
                    "compose": command(engine, ["compose", "version"])[1].strip(),
                }
        pins = [v["images"] for v in results["fixtures"].values()]
        if any(p != pins[0] for p in pins):
            raise AssertionError("image IDs differ between engines")
        for scenario, count in [("cold", 3), ("warm", 10)]:
            if scenario == "warm":
                # Initialize each database outside warm timing; preserve its volumes.
                for engine in engines:
                    sample(engine, "warm-setup", 0)
            for index in range(count):
                for engine in (
                    engines[index % len(engines) :] + engines[: index % len(engines)]
                ):
                    sample(engine, scenario, index + 1)
        # Verify actual host content after timing so this probe cannot prewarm images.
        folder = project / "infra/migrations"
        entry = next(path for path in sorted(folder.iterdir()) if path.is_file())
        expected = hashlib.sha256(entry.read_bytes()).hexdigest()
        for engine in engines:
            with preparation_deadline(180, cleanup_reserve=30):
                code, content = command(
                    engine,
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
                        "pgvector/pgvector:pg18",
                        "/migrations/" + entry.name,
                    ],
                    checked=False,
                )
                results["fixtures"][engine["name"]]["host_bind_verified"] = (
                    code == 0 and content.split() and content.split()[0] == expected
                )
        results["workload_samples_passed"] = all(
            s["passed"] for s in results["samples"]
        )
        results["passed"] = results["workload_samples_passed"] and all(
            fixture["host_bind_verified"] for fixture in results["fixtures"].values()
        )
    finally:
        for engine in engines:
            with preparation_deadline(180, cleanup_reserve=30):
                command(
                    engine,
                    compose + ["down", "--volumes", "--timeout", "2"],
                    checked=False,
                )
        output.write_text(json.dumps(results, indent=2) + "\n")
    return results


def minimal(engines, project, archive, output):
    """Create/start of /bin/true after untimed image materialization; no app claim."""
    verify_owned(engines)
    results = {
        "samples": [],
        "passed": False,
        "image": "pgvector/pgvector:pg18",
        "preparation": "images loaded and /bin/true executed before measurement",
    }

    def command(engine, *args, checked=True):
        with subprocess.Popen(
            [
                "/opt/homebrew/bin/docker",
                "--config",
                str(engine["config"]),
                "--host",
                "unix://" + str(engine["endpoint"]),
                *map(str, args),
            ],
            env={"PATH": os.defpath, "HOME": str(output.parent)},
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        ) as process:
            try:
                stdout, _ = process.communicate(timeout=remaining_case_timeout(130))
            except BaseException:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=remaining_case_timeout(2))
                raise
        if checked and process.returncode:
            raise RuntimeError(
                f"{engine['name']} {args[0]} exited {process.returncode}"
            )
        return stdout.strip()

    for engine in engines:
        with preparation_deadline(180, 30):
            command(engine, "load", "-i", archive)
            command(
                engine,
                "run",
                "--rm",
                "--network",
                "none",
                "--entrypoint",
                "/bin/true",
                results["image"],
            )
    for index in range(3):
        for engine in engines[index:] + engines[:index]:
            for bind in (False, True):
                row = {
                    "engine": engine["name"],
                    "bind": bind,
                    "index": index + 1,
                    "passed": False,
                }
                results["samples"].append(row)
                name = "startup-minimal-" + uuid4().hex[:12]
                started = time.monotonic()
                with preparation_deadline(15, 5):
                    try:
                        args = [
                            "create",
                            "--name",
                            name,
                            "--network",
                            "none",
                            "--entrypoint",
                            "/bin/true",
                        ]
                        if bind:
                            args += [
                                "--mount",
                                f"type=bind,source={project / 'infra/migrations'},target=/migrations,readonly",
                            ]
                        command(engine, *args, results["image"])
                        row["create_seconds"] = time.monotonic() - started
                        then = time.monotonic()
                        command(engine, "start", name)
                        row["start_seconds"] = time.monotonic() - then
                        row["create_start_seconds"] = time.monotonic() - started
                        if command(engine, "wait", name) != "0":
                            raise AssertionError(
                                "minimal process did not exit successfully"
                            )
                        row["passed"] = True
                    except (
                        OSError,
                        ValueError,
                        RuntimeError,
                        AssertionError,
                        subprocess.SubprocessError,
                    ) as error:
                        row["error"] = str(error)
                    finally:
                        command(engine, "rm", "--force", name, checked=False)
                        row["cleanup"] = name not in command(
                            engine, "ps", "--all", "--format", "{{.Names}}"
                        )
                        row["total_seconds"] = time.monotonic() - started
                        row["passed"] &= row["cleanup"]
                        output.write_text(json.dumps(results, indent=2) + "\n")
                print(
                    engine["name"],
                    "minimal",
                    bind,
                    row.get("create_start_seconds"),
                    row["passed"],
                    flush=True,
                )
    results["passed"] = all(row["passed"] for row in results["samples"])
    output.write_text(json.dumps(results, indent=2) + "\n")
    return results
