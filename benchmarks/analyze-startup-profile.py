#!/usr/bin/env python3
"""Validate loss accounting and summarize detailed startup profiles, offline only.

CPU/elapsed differences are observed off-CPU time, not an I/O attribution.
Aggregate envelopes and nested phase totals must never be added as wall coverage.
"""

import argparse
import json
from collections import defaultdict
from pathlib import Path


def require(condition, message):
    if not condition:
        raise ValueError(message)


def analyze(data, *, allow_timing_only=False):
    require(
        all(data.get(k) for k in ("passed", "runtime_cleanup", "production_unchanged")),
        "fixture not qualified",
    )
    require(data.get("startup_trace_mode") == "detail", "not a detailed trace")
    profiles = data["startup_profiles"]
    footers = data["startup_trace_footers"]
    require(footers, "missing trace footer")
    require(len({f["process"] for f in footers}) == len(footers), "duplicate footer")
    require(
        all(
            f["dropped"] == f["write_errors"] == 0 and f["attempted"] == f["emitted"]
            for f in footers
        ),
        "trace loss",
    )
    require(
        sum(f["emitted"] for f in footers)
        == len(profiles) + len(data["startup_timings"]),
        "trace count mismatch",
    )
    host_spans = {
        row["span_id"]
        for row in data["startup_timings"]
        if row["clock"] == "host_monotonic"
    }
    groups, links = defaultdict(list), {}
    boots = set()
    for record in profiles:
        require(
            record.get("host_parent") in host_spans, "missing host span correlation"
        )
        domain, page = record["domain"], record["profile"]
        if domain == "guest_link":
            summary = page["summary"]
            require(
                summary and not summary["lost"], "missing or overwritten guest report"
            )
            request = summary["request"]
            require(request not in links, "duplicate guest request")
            links[request] = summary["pages"]
        else:
            require(domain in ("host", "guest"), "unknown profile domain")
            groups[domain, page["metadata"]["request"]].append(page)
    stages = defaultdict(
        lambda: {
            "rows": 0,
            "elapsed_ns": 0,
            "cpu_ns": 0,
            "count": 0,
            "bytes": 0,
            "items": 0,
            "failed": 0,
        }
    )
    nested = defaultdict(
        lambda: {"elapsed_ns": 0, "cpu_ns": 0, "count": 0, "bytes": 0, "failed": 0}
    )
    device_observations = []
    memory_observations = []
    cpu_over_wall = 0
    for (domain, request), pages in groups.items():
        meta = pages[0]["metadata"]
        count = pages[0]["pages"]
        require(
            meta["version"] == 1 and meta["clock"] == "os_monotonic",
            "unsupported profile schema",
        )
        require(
            all(
                meta[k] == 0
                for k in ("dropped", "stack_errors", "device_sample_errors")
            ),
            "profile loss or sampling error",
        )
        require(meta.get("memory_sample_errors", 0) == 0, "guest memory sampling error")
        require(meta["outcome"] == "ok", "failed profile request")
        require(
            len(pages) == count
            and sorted(p["page"] for p in pages) == list(range(count)),
            "missing or duplicate page",
        )
        require(
            all(p["metadata"] == meta and p["pages"] == count for p in pages),
            "page metadata mismatch",
        )
        if domain == "guest":
            require(links.pop(request, None) == count, "guest correlation missing")
        rows = [r for p in pages for r in p["rows"]]
        require(len(rows) == meta["emitted"], "row count mismatch")
        by_id = {r["id"]: r for r in rows}
        ids = set(by_id)
        require(len(ids) == len(rows), "duplicate row id")
        for row in rows:
            if domain == "guest" and row["stage"] == "layer_request":
                boots.add(row["subject"])
            require(row["parent"] == 0 or row["parent"] in ids, "missing parent")
            require(row["kind"] in ("span", "aggregate", "sample"), "unknown row kind")
            require(row["end_ns"] >= row["start_ns"] >= 0, "invalid interval")
            require(
                all(
                    row[k] >= 0
                    for k in ("elapsed_ns", "count", "bytes", "items", "failed")
                ),
                "negative counter",
            )
            if row["kind"] != "sample":
                require(
                    row["cpu_ns"] is not None and row["cpu_ns"] >= 0,
                    "missing thread CPU",
                )
                cpu_over_wall += row["cpu_ns"] > row["elapsed_ns"]
                stage = stages[f"{domain}/{row['kind']}/{row['stage']}"]
                stage["rows"] += 1
                if row["kind"] == "aggregate":
                    parent = by_id.get(row["parent"], {}).get("stage", "root")
                    part = nested[f"{domain}/{parent}/{row['stage']}"]
                    for key in part:
                        part[key] += row[key]
                for key in (
                    "elapsed_ns",
                    "cpu_ns",
                    "count",
                    "bytes",
                    "items",
                    "failed",
                ):
                    stage[key] += row[key]
            if domain == "guest" and row.get("memory") is not None:
                require(row["kind"] == "sample" and all(isinstance(value, int) and value >= 0
                        for value in row["memory"].values()), "invalid memory sample")
                memory_observations.append({"guest_ns": row["start_ns"], "process": meta["process"],
                                            "request": request, "bytes": row["memory"]})
            if domain == "guest" and (row["device_before"] or row["device_after"]):
                device_observations.append(
                    {
                        k: row[k]
                        for k in (
                            "stage",
                            "start_ns",
                            "end_ns",
                            "device_before",
                            "device_after",
                        )
                    }
                )
    require(not links, "undrained guest reports")
    require(len(boots) <= 1, "guest boot changed within profile")
    timing_only = (allow_timing_only and not profiles and len(host_spans) >= 4
                   and all(row['clock'] == 'host_monotonic' for row in data['startup_timings']))
    require(timing_only or (any(k.startswith("guest/") for k in stages)
                            and any(k.startswith("host/") for k in stages)),
            "missing host or guest detail")
    peaks = defaultdict(int)
    device_windows = defaultdict(list)
    for observation in device_observations:
        for side in ("device_before", "device_after"):
            for device, counters in (observation[side] or {}).items():
                require(len(counters) >= 11, "short disk stats")
                peaks[device] = max(peaks[device], counters[8])
                timestamp = observation[
                    "start_ns" if side == "device_before" else "end_ns"
                ]
                device_windows[device].append((timestamp, counters))
    require(peaks or timing_only, "no guest disk observations")
    disk_windows = {}
    for device, observations in device_windows.items():
        observations.sort(key=lambda item: item[0])
        first_time, first = observations[0]
        last_time, last = observations[-1]
        indices = {
            "reads_completed": 0,
            "sectors_read": 2,
            "read_ms": 3,
            "writes_completed": 4,
            "sectors_written": 6,
            "write_ms": 7,
            "io_ms": 9,
            "weighted_io_ms": 10,
        }
        delta = {name: last[index] - first[index] for name, index in indices.items()}
        require(
            all(value >= 0 for value in delta.values()), "disk counters went backwards"
        )
        delta.update(
            read_bytes=delta["sectors_read"] * 512,
            write_bytes=delta["sectors_written"] * 512,
        )
        disk_windows[device] = {
            "first_ns": first_time,
            "last_ns": last_time,
            "delta": delta,
            "observed_outstanding_max": peaks[device],
        }

    return {
        "requests": len(groups),
        "timing_only": timing_only,
        "guest_observation_scope": "unmeasured in timing-only reuse" if timing_only else "correlated profiled work",
        "guest_boot_ids": sorted(boots),
        "records": len(profiles),
        "stages": dict(sorted(stages.items())),
        "operations_by_parent_phase": dict(sorted(nested.items())),
        "observed_outstanding_max": dict(peaks),
        "guest_wide_disk_windows": disk_windows,
        "device_observations": device_observations,
        "guest_memory_observations": memory_observations,
        "guest_memory_peak_bytes": {key: max(row["bytes"][key] for row in memory_observations
                                             if key in row["bytes"])
                                    for key in sorted({key for row in memory_observations for key in row["bytes"]})},
        "cpu_over_elapsed_rows": cpu_over_wall,
        "limitations": [
            "Nested spans and aggregates overlap; totals are not additive wall contributions.",
            "Aggregate first/last timestamps are envelopes, not contiguous intervals.",
            "Elapsed minus thread CPU is off-CPU time; its cause is unclassified.",
            "Disk counters are guest-wide; 50ms samples and endpoints can miss peaks.",
            "No phase-correlated HVF exit, wakeup or kernel scheduler counters.",
            "Guest memory samples are process/global counters, not request-owned allocations; they are never aligned to host sampler origins.",
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.write_text(
        json.dumps(analyze(json.loads(args.receipt.read_text())), indent=2) + "\n"
    )


if __name__ == "__main__":
    main()
