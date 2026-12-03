"""Bounded, payload-free startup observations across Docker event variants."""


def event_record(event):
    row = {key: event.get(key) for key in ("Type", "Action", "time", "timeNano")}
    row["id"] = (event.get("Actor") or {}).get("ID") or event.get("id")
    return row


def health_record(detail):
    state = detail.get("State", {})
    health = state.get("Health") or {}
    probes = [{key: probe.get(key) for key in ("Start", "End", "ExitCode")}
              for probe in (health.get("Log") or [])[-5:]]
    return {"status": state.get("Status"), "health": health.get("Status"),
            "oom_killed": state.get("OOMKilled"),
            "docker_started_at": state.get("StartedAt"), "probes": probes}
