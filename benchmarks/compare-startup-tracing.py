#!/usr/bin/env python3
"""Compare ordered same-binary off/detail startup pairs without running engines."""

import argparse
import hashlib
import importlib.util
import json
from collections import defaultdict
from pathlib import Path
from statistics import median

spec = importlib.util.spec_from_file_location(
    "detail", Path(__file__).with_name("analyze-startup-profile.py")
)
detail = importlib.util.module_from_spec(spec)
spec.loader.exec_module(detail)


def compare(paths):
    groups = defaultdict(list)
    identity = None
    for path in paths:
        data = json.loads(path.read_text())
        detail.require(
            all(
                data.get(k)
                for k in ("passed", "runtime_cleanup", "production_unchanged")
            ),
            "unqualified fixture",
        )
        detail.require(data["elapsed_seconds"] <= 180, "fixture deadline exceeded")
        signature = (
            data["sha256"],
            data["configured_cpu_count"],
            data["configured_memory_mib"],
        )
        if identity is None:
            identity = signature
        detail.require(signature == identity, "binary or capacity mismatch")
        comparison = data["startup_comparison"]
        detail.require(len(comparison["samples"]) == 1, "expected one cold sample")
        sample = comparison["samples"][0]
        detail.require(
            sample["scenario"] == "first-use"
            and sample["passed"]
            and sample["cleanup"],
            "cold fixture incomplete",
        )
        detail.require(sample["oom_killed"] == [False] * 4, "OOM or missing status")
        detail.require(
            comparison["host_resources"]["sampling_errors"] == 0,
            "resource sampling errors",
        )
        mode = data["startup_trace_mode"]
        analysis = detail.analyze(data) if mode == "detail" else None
        if mode == "off":
            detail.require(
                not data["startup_profiles"]
                and not data["startup_timings"]
                and not data["startup_trace_footers"],
                "off trace enabled",
            )
        detail.require(mode in ("detail", "off"), "invalid control mode")
        metrics = {
            "import_seconds": comparison["image_load_seconds"],
            "create_seconds": sample["create_seconds"],
            "cold_compose_seconds": sample["compose_seconds"],
            "combined_seconds": comparison["load_to_ready_seconds"],
            "engine_tree_cpu_seconds": comparison["host_resources"]["cpu_seconds"],
        }
        groups[data["service_archive_sha256"]].append(
            {
                "file": path.name,
                "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                "mode": mode,
                "metrics": metrics,
                "images": comparison["images"],
                "host_load_before": sample["load_before"],
                "guest_memory": sample["memory"],
                "resources": comparison["host_resources"],
                "analysis": analysis,
            }
        )
    result = []
    for archive, rows in groups.items():
        detail.require(
            [r["mode"] for r in rows]
            == ["off", "detail", "detail", "off", "off", "detail"],
            "expected three alternating pairs",
        )
        detail.require(
            all(r["images"] == rows[0]["images"] for r in rows),
            "image identity mismatch",
        )
        pairs = []
        for index in range(0, 6, 2):
            pair = {r["mode"]: r for r in rows[index : index + 2]}
            delta = {
                k: pair["detail"]["metrics"][k] - v
                for k, v in pair["off"]["metrics"].items()
            }
            percent = {k: 100 * v / pair["off"]["metrics"][k] for k, v in delta.items()}
            pairs.append(
                {
                    "order": [r["mode"] for r in rows[index : index + 2]],
                    "delta_seconds": delta,
                    "delta_percent": percent,
                }
            )
        stages = {}
        for collection in ("stages", "operations_by_parent_phase"):
            keys = {k for r in rows if r["analysis"] for k in r["analysis"][collection]}
            stages[collection] = {
                k: {
                    metric: median(
                        r["analysis"][collection].get(k, {}).get(metric, 0)
                        for r in rows
                        if r["analysis"]
                    )
                    for metric in next(
                        r["analysis"][collection][k]
                        for r in rows
                        if r["analysis"] and k in r["analysis"][collection]
                    )
                }
                for k in sorted(keys)
            }
        result.append(
            {
                "archive_sha256": archive,
                "samples": [
                    {k: v for k, v in r.items() if k != "analysis"} for r in rows
                ],
                "pairs": pairs,
                "median_paired_delta_seconds": {
                    k: median(p["delta_seconds"][k] for p in pairs)
                    for k in pairs[0]["delta_seconds"]
                },
                "median_paired_delta_percent": {
                    k: median(p["delta_percent"][k] for p in pairs)
                    for k in pairs[0]["delta_percent"]
                },
                "median_metrics": {
                    mode: {
                        k: median(r["metrics"][k] for r in rows if r["mode"] == mode)
                        for k in rows[0]["metrics"]
                    }
                    for mode in ("off", "detail")
                },
                "detail_medians": stages,
            }
        )
    detail.require(result, "no fixtures")
    return {
        "binary_sha256": identity[0],
        "cpus": identity[1],
        "memory_mib": identity[2],
        "workloads": result,
        "limitations": [
            "Three paired observations are descriptive, not a statistical guarantee.",
            "Detailed phase sums overlap; they are measured with tracing enabled.",
            "Whole-run overhead cannot correct each individual phase.",
            "No hypervisor or kernel causation follows from elapsed-minus-thread-CPU.",
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", nargs="+", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    args.output.write_text(json.dumps(compare(args.receipts), indent=2) + "\n")


if __name__ == "__main__":
    main()
