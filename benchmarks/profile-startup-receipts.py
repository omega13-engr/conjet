#!/usr/bin/env python3
"""Audit retained startup traces; never start an engine or alter benchmark data.

Intervals are compared only inside one receipt's host clock. Guest durations
are work totals, not wall-clock contributions. No inferred CPU or I/O attribution.
"""

import argparse
import hashlib
import json
from collections import defaultdict
from pathlib import Path
from statistics import median


def union(intervals):
    result = []
    for start, end in sorted(intervals):
        if end < start:
            raise ValueError("negative interval")
        if result and start <= result[-1][1]:
            result[-1] = (result[-1][0], max(end, result[-1][1]))
        else:
            result.append((start, end))
    return result


def duration(intervals):
    return sum(end - start for start, end in union(intervals))


def overlap(left, right):
    return duration(
        [
            (max(a, c), min(b, d))
            for a, b in union(left)
            for c, d in union(right)
            if max(a, c) < min(b, d)
        ]
    )


def analyze(data):
    if (
        not data.get("passed")
        or not data.get("production_unchanged")
        or not data.get("runtime_cleanup")
    ):
        raise ValueError(
            "receipt does not prove passing fixture, cleanup and production preservation"
        )
    comparison = data["startup_comparison"]
    cold = [s for s in comparison["samples"] if s["scenario"] == "first-use"]
    if len(cold) != 1:
        raise ValueError("exactly one cold sample required")
    sample = cold[0]
    ids = {
        e["id"] for e in sample["events"] if e.get("Action") == "create" and e.get("id")
    }
    traces = data["startup_timings"]
    if len(traces) >= 4096:
        raise ValueError("trace cap reached: completeness is unknown")
    host, guest = defaultdict(list), defaultdict(list)
    for e in traces:
        elapsed = e["elapsed_ns"]
        if not isinstance(elapsed, int) or elapsed < 0:
            raise ValueError("invalid duration")
        if e["clock"] == "host_monotonic":
            start = e["start_ns"]
            if not isinstance(start, int) or start < 0:
                raise ValueError("invalid host timestamp")
            host[e["stage"]].append((start, start + elapsed, e))
        elif e["clock"] == "guest_monotonic":
            guest[e["stage"]].append(e)
        else:
            raise ValueError("unknown clock")
    creates = [
        (a, b, e) for a, b, e in host["create_total"] if e.get("container_id") in ids
    ]
    if not ids or len(creates) != len(ids):
        raise ValueError(
            "cold create events cannot be correlated one-to-one with host spans"
        )
    windows = [(a, b) for a, b, _ in creates]
    create_union = duration(windows)
    envelope = max(b for _, b in windows) - min(a for a, _ in windows)
    stages = {}
    for stage, entries in host.items():
        intervals = [(a, b) for a, b, _ in entries]
        stages[stage] = {
            "count": len(entries),
            "sum_seconds": sum(b - a for a, b in intervals) / 1e9,
            "union_seconds": duration(intervals) / 1e9,
            "cold_create_overlap_seconds": overlap(intervals, windows) / 1e9,
        }
    preparation = [(a, b) for a, b, _ in host["guest_layer_preparation"]]
    transfer = [(a, b) for a, b, _ in host["layer_transfer"]]
    covered = overlap(preparation + transfer, windows)
    import_parents = [(a, b) for a, b, _ in host["layer_receipt_publication"]]
    decode = [(a, b) for a, b, _ in host["layer_decompression_diffid"]]
    streamed = [(a, b) for a, b, _ in host["layer_stream_validation"]]
    return {
        "import_seconds": comparison["image_load_seconds"],
        "cold_compose_seconds": sample["compose_seconds"],
        "cold_cli_create_seconds": sample["create_seconds"],
        "post_create_seconds": sample["compose_seconds"] - sample["create_seconds"],
        "create_fraction": sample["create_seconds"] / sample["compose_seconds"],
        "cold_create_union_seconds": create_union / 1e9,
        "cold_create_envelope_seconds": envelope / 1e9,
        "cold_create_parallel_work_seconds": (
            sum(b - a for a, b in windows) - create_union
        )
        / 1e9,
        "preparation_or_transfer_coverage_seconds": covered / 1e9,
        "create_unattributed_seconds": (create_union - covered) / 1e9,
        "import_receipt_union_seconds": duration(import_parents) / 1e9,
        # Streaming decodes, hashes and parses together. A separate decode
        # time cannot be inferred from that interval.
        "import_decode_inside_receipt_seconds": (
            None if streamed else overlap(import_parents, decode) / 1e9
        ),
        "import_stream_validation_inside_receipt_seconds": (
            overlap(import_parents, streamed) / 1e9 if streamed else None
        ),
        "host_stages": stages,
        "guest_work_totals_seconds": {
            stage: sum(e["elapsed_ns"] for e in events) / 1e9
            for stage, events in guest.items()
        },
        "cold_containers": [
            {
                "container_id": e["container_id"],
                "start_seconds": a / 1e9,
                "elapsed_seconds": (b - a) / 1e9,
            }
            for a, b, e in sorted(creates, key=lambda x: x[0])
        ],
        "limitations": [
            "This is an analysis of retained instrumented runs, not a new live profile.",
            "Stage unions overlap; do not add rows. Interval coverage is not a dependency critical-path proof.",
            "Guest spans have no start timestamps or thread IDs; concurrency and exclusive guest wall time are unknown.",
            "No tracing-disabled control: instrumentation overhead is unmeasured.",
            "Validation includes parent reconstruction, hashing, decompression and archive processing; individual costs are unknown.",
            "Extraction includes filesystem construction and receipt work; CPU versus I/O wait is unknown.",
            "No block queue, per-operation syscall, HVF-exit or vCPU scheduling attribution is available.",
            "Below the trace cap does not prove no log loss. Receipts lack an emitted/dropped-event footer.",
        ],
    }


def complete_median(values):
    return None if None in values else median(values)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", nargs="+", type=Path)
    args = parser.parse_args()
    results = []
    for path in args.receipts:
        raw = path.read_bytes()
        results.append(
            {
                "source": str(path),
                "source_sha256": hashlib.sha256(raw).hexdigest(),
                **analyze(json.loads(raw)),
            }
        )
    keys = [
        "import_seconds",
        "cold_compose_seconds",
        "cold_cli_create_seconds",
        "post_create_seconds",
        "create_fraction",
        "cold_create_union_seconds",
        "preparation_or_transfer_coverage_seconds",
        "create_unattributed_seconds",
        "import_receipt_union_seconds",
        "import_decode_inside_receipt_seconds",
        "import_stream_validation_inside_receipt_seconds",
    ]
    print(
        json.dumps(
            {
                "schema_version": 1,
                "samples": results,
                "medians": {
                    key: complete_median([result[key] for result in results])
                    for key in keys
                },
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
