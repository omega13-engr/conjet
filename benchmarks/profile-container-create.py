#!/usr/bin/env python3
"""Attribute retained container-create spans without aligning host/guest clocks."""

import argparse
import hashlib
import html
import importlib.util
import itertools
import json
import re
from collections import Counter, defaultdict
from pathlib import Path


def module(filename):
    spec = importlib.util.spec_from_file_location(
        filename, Path(__file__).with_name(filename)
    )
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


detail = module("analyze-startup-profile.py")
intervals = module("profile-startup-receipts.py")
require = detail.require


def lineage(identifier, spans):
    result, seen = [], set()
    while identifier is not None:
        require(
            identifier in spans and identifier not in seen, "missing/cyclic host parent"
        )
        seen.add(identifier)
        result.append(identifier)
        identifier = spans[identifier].get("parent_span_id")
    return result


def partition(rows, start, end, key):
    """Disjoint coverage by deepest enclosing span; aggregates are not intervals."""
    candidates = []
    for row in rows:
        if row.get("kind") == "aggregate" or row.get("kind") == "sample":
            continue
        left, right = max(start, row["start_ns"]), min(end, row["end_ns"])
        if left < right:
            candidates.append((left, right, row))
    boundaries = sorted({start, end, *[t for a, b, _ in candidates for t in (a, b)]})
    totals, segments = Counter(), []
    for a, b in itertools.pairwise(boundaries):
        active = [r for left, right, r in candidates if left <= a and b <= right]
        deepest = max(active, key=lambda r: r["depth"]) if active else None
        require(
            not deepest or sum(r["depth"] == deepest["depth"] for r in active) == 1,
            "overlapping sibling spans cannot be assigned exclusive coverage",
        )
        label = key(deepest) if deepest else "unattributed"
        totals[label] += b - a
        if (
            segments
            and segments[-1]["category"] == label
            and segments[-1]["end_ns"] == a
        ):
            segments[-1]["end_ns"] = b
        else:
            segments.append({"start_ns": a, "end_ns": b, "category": label})
    return dict(totals), segments


def concurrency(windows):
    points = sorted({t for window in windows for t in window})
    counts = Counter()
    gaps = []
    for a, b in itertools.pairwise(points):
        count = sum(left <= a and b <= right for left, right in windows)
        counts[count] += b - a
        if count == 0:
            gaps.append({"start_ns": a, "end_ns": b})
    return {
        "coverage_by_active_creates_ns": dict(sorted(counts.items())),
        "idle_gaps": gaps,
        "max_active": max(counts, default=0),
    }


def correlate_stream_io(profiles, requests, root, chains):
    """Join exact wire IDs within one create lineage; never align clocks."""
    pages = defaultdict(list)
    for record in profiles:
        if (record["domain"] == "host"
                and record.get("subject", "").startswith("stream-request:")
                and root in chains[record["host_parent"]]):
            pages[record["subject"]].append(record)
    result = []
    for subject, records in pages.items():
        wire_id = subject.removeprefix("stream-request:")
        require(re.fullmatch(r"[a-f0-9]{32}", wire_id), "invalid stream wire request ID")
        matches = [r for r in requests if r["request"].endswith(":" + wire_id)]
        require(len(matches) == 1, "stream I/O guest request correlation missing/ambiguous")
        parents = {r["host_parent"] for r in records}
        require(len(parents) == 1, "stream I/O host parent mismatch")
        work = [r for page in records for r in page["profile"]["rows"] if r["kind"] == "aggregate"]
        require({r["stage"] for r in work} == {"stream_source_read", "stream_socket_write"}
                and len(work) == 2, "missing stream I/O aggregates")
        require(work[0]["bytes"] == work[1]["bytes"] and work[0]["count"] == work[1]["count"]
                and all(r["failed"] == 0 for r in work), "stream I/O counts differ or operation failed")
        guest_bytes = sum(r["bytes"] for r in matches[0]["nested_work"]
                          if r["kind"] == "aggregate" and r["stage"] == "stream_compressed_read")
        require(guest_bytes == work[0]["bytes"], "stream host/guest bytes differ")
        result.append({"guest_request": matches[0]["request"], "wire_request_id": wire_id,
                       "host_parent": records[0]["host_parent"], "operations": work})
    return result


def analyze(data, identities):
    comparison = data["startup_comparison"]
    creation_only = comparison.get('measurement') == 'creation-only'
    reuse = creation_only and comparison.get('cache_state') in ('reuse', 'restart')
    detail.analyze(data, allow_timing_only=reuse)
    cold = [s for s in comparison['samples']
            if s['scenario'] == 'first-use' or (creation_only and s['scenario'].endswith('-create'))]
    require(len(cold) == 1, "expected one cold sample")
    ids = {e["id"] for e in cold[0]["events"] if e.get("Action") == "create" and e.get("Type") == "container"}
    host = [
        dict(r, end_ns=r["start_ns"] + r["elapsed_ns"])
        for r in data["startup_timings"]
        if r["clock"] == "host_monotonic"
    ]
    require(len({r["process"] for r in host}) == 1, "multiple host process clocks")
    spans = {r["span_id"]: r for r in host}
    require(len(spans) == len(host), "duplicate host span")
    chains = {i: lineage(i, spans) for i in spans}
    creates = [
        r for r in host if r["stage"] == "create_total" and r["container_id"] in ids
    ]
    require(len(creates) == len(ids) == 4, "cold container correlation incomplete")
    creates.sort(key=lambda r: r["start_ns"])
    first = min(r["start_ns"] for r in creates)
    last = max(r["end_ns"] for r in creates)
    links = {}
    pages = defaultdict(list)
    for record in data["startup_profiles"]:
        if record["domain"] == "guest_link":
            links[record["profile"]["summary"]["request"]] = record
        elif record["domain"] == "guest":
            pages[record["profile"]["metadata"]["request"]].append(record["profile"])
    images = {i["id"] for i in data["startup_comparison"]["images"]}
    containers = []
    for root in creates:
        descendants = [
            dict(r, depth=len(chains[r["span_id"]]) - len(chains[root["span_id"]]))
            for r in host
            if root["span_id"] in chains[r["span_id"]] and r is not root
        ]
        transfer = {
            r["container_id"] for r in descendants if r["stage"] == "layer_transfer"
        }
        image_ids = transfer & images
        labels = {identities[d] for d in transfer if d in identities}
        if reuse and not image_ids:
            created = {r['container_id']: r['image'] for r in cold[0].get('created', [])}
            config = created.get(root['container_id'])
            require(config in images and config in identities and config in data.get('creation_bindings', {}),
                    'reuse image identity lacks inspected/persisted binding')
            binding = data['creation_bindings'][config]
            inspected = {r['config_digest']: r['package_digest']
                         for r in data.get('creation_guest_before', {}).get('installed_images', [])}
            require(isinstance(binding, str) and re.fullmatch(r'layer:sha256:[a-f0-9]{64}', binding)
                    and inspected.get(config) == binding, 'reuse guest binding differs from inspection')
            image_ids, labels = {config}, {identities[config]}
        require(len(image_ids) == len(labels) == 1,
                "image identity cannot be established from transferred content")
        manifests = {
            r["container_id"]
            for r in descendants
            if r["stage"] in ("guest_layer_preparation", "guest_layer_finalize")
        }
        require(len(manifests) == 1 or (reuse and not manifests), "missing/ambiguous manifest correlation")
        exclusive, segments = partition(
            descendants, root["start_ns"], root["end_ns"], lambda r: r["stage"]
        )
        totals = defaultdict(lambda: {"elapsed_ns": 0, "cpu_ns": 0, "count": 0})
        for r in descendants:
            for k in ("elapsed_ns", "cpu_ns"):
                totals[r["stage"]][k] += r[k]
            totals[r["stage"]]["count"] += 1
        requests = []
        guest_totals = defaultdict(
            lambda: {"elapsed_ns": 0, "cpu_ns": 0, "count": 0, "bytes": 0, "items": 0}
        )
        guest_exclusive = Counter()
        guest_windows = []
        for request, link in links.items():
            if root["span_id"] not in chains[link["host_parent"]]:
                continue
            request_pages = pages[request]
            meta = request_pages[0]["metadata"]
            rows = [
                r for p in request_pages for r in p["rows"] if r["kind"] != "sample"
            ]
            by_id = {r["id"]: r for r in rows}
            roots = [r for r in rows if r["kind"] == "span" and r["parent"] == 0]
            require(len(roots) == 1, "guest request needs one root span")
            guest_root = roots[0]
            guest_windows.append((guest_root["start_ns"], guest_root["end_ns"]))
            nested = []
            for row in rows:
                if row["kind"] == "aggregate":
                    parent = by_id.get(row["parent"], {}).get("stage", "root")
                    category = "aggregate/" + parent + "/" + row["stage"]
                else:
                    category = "span/" + row["stage"]
                for k in ("elapsed_ns", "cpu_ns", "count", "bytes", "items"):
                    guest_totals[category][k] += row[k]
                if row["kind"] != "span" or row["id"] == guest_root["id"]:
                    continue
                depth = 0
                parent = row["parent"]
                seen = {row["id"]}
                while parent:
                    require(
                        parent in by_id and parent not in seen, "invalid guest parent"
                    )
                    seen.add(parent)
                    depth += 1
                    parent = by_id[parent]["parent"]
                nested.append(dict(row, depth=depth))
            cover, _ = partition(
                nested,
                guest_root["start_ns"],
                guest_root["end_ns"],
                lambda r: r["stage"],
            )
            if "unattributed" in cover:
                residual = cover.pop("unattributed")
                cover[
                    "upload_write"
                    if guest_root["stage"] == "upload_write"
                    else "request_control_unattributed"
                ] = residual
            guest_exclusive.update(cover)
            requests.append(
                {
                    "request": request,
                    "action": link["profile"]["action"],
                    "host_parent": link["host_parent"],
                    "subject": link["subject"],
                    "guest_clock": meta["clock"],
                    "guest_process": meta["process"],
                    "guest_thread": meta["thread"],
                    "guest_start_ns": guest_root["start_ns"],
                    "guest_end_ns": guest_root["end_ns"],
                    "guest_cpu_ns": guest_root["cpu_ns"],
                    "nested_work": [{k: r[k] for k in ("id", "parent", "kind", "stage", "elapsed_ns", "cpu_ns", "count", "bytes", "items")} for r in rows],
                }
            )
        stream_io = correlate_stream_io(data["startup_profiles"], requests, root["span_id"], chains)
        if stream_io:
            payloads = {r["span_id"]: r for r in descendants if r["stage"] == "stream_payload_send"}
            require({r["host_parent"] for r in stream_io} == set(payloads), "incomplete stream I/O coverage")
            for transfer in stream_io:
                require(all(r["bytes"] == payloads[transfer["host_parent"]]["bytes"]
                            for r in transfer["operations"]), "stream I/O payload bytes differ")
        require(requests or reuse, "no correlated guest requests")
        guest_union = intervals.duration(guest_windows)
        require(
            guest_union == sum(b - a for a, b in guest_windows),
            "concurrent guest requests within container: cannot sum exclusive partitions",
        )
        mounts = [
            r["elapsed_ns"]
            for r in data["startup_timings"]
            if r["clock"] == "guest_monotonic"
            and r["stage"] == "root_mount_ns"
            and r["subject_id"] == root["container_id"]
        ]
        containers.append(
            {
                "container_id": root["container_id"],
                "image_config_digest": next(iter(image_ids)),
                "image_label": next(iter(labels)),
                "manifest_digest": next(iter(manifests), None),
                "image_identity_source": "inspected config and persisted guest binding" if reuse else "transferred config and finalize manifest",
                "guest_snapshot_binding": data.get('creation_bindings', {}).get(next(iter(image_ids))),
                "host_create_span_id": root["span_id"],
                "owner_entry_relative_ns": root["start_ns"] - first,
                "owner_return_relative_ns": root["end_ns"] - first,
                "owner_elapsed_ns": root["elapsed_ns"],
                "owner_thread_cpu_ns": root["cpu_ns"],
                "owner_elapsed_minus_cpu_ns": root["elapsed_ns"] - root["cpu_ns"],
                "host_exclusive_coverage_ns": exclusive,
                "host_nested_totals": dict(totals),
                "host_segments_relative_to_first_owner_ns": [
                    dict(s, start_ns=s["start_ns"] - first, end_ns=s["end_ns"] - first)
                    for s in segments
                ],
                "guest_requests": requests,
                "host_stream_io": stream_io,
                "guest_action_counts": dict(Counter(r["action"] for r in requests)),
                "guest_request_union_ns": guest_union,
                "guest_exclusive_coverage_ns": dict(guest_exclusive),
                "guest_nested_work_totals": dict(guest_totals),
                "start_phase_root_mount_durations_ns": mounts,
                "missing_create_boundaries": [
                    "HTTP body read/JSON parsing and route admission before owner span",
                    "early image lookup/initial ledger acquisition not split",
                    "metadata publication not split from owner residual",
                    "HTTP response serialization/write/client receipt after owner span",
                ],
                "writable_root_note": "Root mount duration belongs to start, not create; upper/work directory setup is not separately timed.",
            }
        )
    windows = [(r["start_ns"] - first, r["end_ns"] - first) for r in creates]
    schedule = concurrency(windows)
    schedule.update(
        host_owner_envelope_ns=last - first,
        host_owner_union_ns=intervals.duration(windows),
        host_owner_sum_ns=sum(r["elapsed_ns"] for r in creates),
        cli_create_ns=round(cold[0]["create_seconds"] * 1e9),
        cli_duration_minus_owner_envelope_ns=round(cold[0]["create_seconds"] * 1e9)
        - (last - first),
        owner_entry_deltas_ns=[
            b["start_ns"] - a["start_ns"] for a, b in itertools.pairwise(creates)
        ],
        streaming_overlap_caveat="streamed_transfer_preparation includes overlapping transfer and guest work; stream_payload_send includes backpressure; stream_verified_ack can include final preparation. Guest durations are independent nested evidence, never additive to host coverage. guest_layer_finalize is only the final install/bind RPC; old guest_layer_preparation retains its old meaning.",
        caveat="Owner entries proxy server-side arrivals after parsing; Compose send times are absent. CLI-minus-envelope is a duration difference, not clock alignment or exclusive HTTP cost.",
    )
    if data['startup_comparison'].get('measurement') == 'creation-only':
        clients = cold[0].get('client_requests', [])
        require(len(clients) == 4 and {r['container_id'] for r in clients} == ids,
                'client create correlation incomplete')
        client_by_id = {r['container_id']: r for r in clients}
        for container in containers:
            request = client_by_id[container['container_id']]
            require(request['client_elapsed_ns'] > 0 and request['client_end_ns'] - request['client_start_ns'] == request['client_elapsed_ns'],
                    'invalid client duration')
            container['client_create_elapsed_ns'] = request['client_elapsed_ns']
            container['client_elapsed_minus_owner_ns'] = request['client_elapsed_ns'] - container['owner_elapsed_ns']
        schedule['client_create_envelope_ns'] = max(r['client_end_ns'] for r in clients) - min(r['client_start_ns'] for r in clients)
        schedule['client_latency_scope'] = data['startup_comparison']['client_latency_scope']
    return {
        "containers": containers,
        "schedule": schedule,
        "clock_policy": "Host relative clock and guest OS monotonic clock remain separate. Aggregate envelopes are never wall coverage.",
        "missing_api_entry_response_timeline": True,
        "critical_path_inferred": False,
        "timing_only_reuse": reuse and not data['startup_profiles'],
        "guest_work_scope": "correlated profiled requests only; absent requests are not a guest CPU measurement",
    }


def timeline(result, maximum=None, caption=""):
    """Standalone host-clock plot; no guest timestamps are drawn on this axis."""
    # Stable numbered keys keep phases identifiable in grayscale and small previews.
    colors = {
        "stream_payload_send": "#0072B2",
        "stream_verified_ack": "#D55E00",
        "guest_layer_finalize": "#228833",
        "streamed_transfer_preparation": "#882255",
        "profile_drain": "#AA4499",
        "create_ledger_wait": "#CC3311",
        "mount_preparation": "#997700",
        "image_preparation": "#332288",
        "unattributed": "#666666",
        "layer_transfer": "#004488",
        "layer_source_read": "#663300",
        "upload_staging_ack": "#447799",
        "upload_payload_write": "#117777",
        "upload_completion_ack": "#AA3377",
        "guest_layer_preparation": "#556B2F",
    }
    keys = {label: f"{i + 1:02}" for i, label in enumerate(colors)}
    width, left, plot_width = 1280, 280, 960
    measured = result["schedule"]["host_owner_envelope_ns"]
    maximum = measured if maximum is None else maximum
    require(maximum >= measured and maximum > 0, "timeline axis clips measured coverage")
    x = lambda time: left + plot_width * time / maximum
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="550" viewBox="0 0 {width} 550">',
        '<rect width="100%" height="100%" fill="white"/>',
        '<g font-family="sans-serif" fill="#172033">',
        f'<text x="16" y="25" font-size="17">Container creation — host clock only{html.escape(" — " + caption if caption else "")}</text>',
        '<text x="16" y="48" font-size="12">HTTP entry/parsing: not timed → owner create spans below → HTTP response serialization/write: not timed</text>',
        '<text x="16" y="68" font-size="12">Zero = first measured owner entry. Guest work is correlated by IDs, never placed on this axis.</text>',
    ]
    unit, divisor = ('ms', 1e6) if maximum < 1e9 else ('s', 1e9)
    for index in range(11):
        tick = maximum * index / 10
        position = x(tick)
        parts.extend(
            [
                f'<line x1="{position:.2f}" x2="{position:.2f}" y1="90" y2="340" stroke="#e2e8f0"/>',
                f'<text x="{position:.2f}" y="86" font-size="11">{tick / divisor:.3g}{unit}</text>',
            ]
        )
    for i, container in enumerate(result["containers"]):
        y = 108 + i * 58
        parts.extend(
            [
                f'<text x="16" y="{y + 10}" font-size="13">{html.escape(container["image_label"])}</text>',
                f'<text x="16" y="{y + 28}" font-size="11">{container["container_id"][:12]} · {container["owner_elapsed_ns"] / 1e9:.3f}s</text>',
            ]
        )
        for segment in container["host_segments_relative_to_first_owner_ns"]:
            a, b = segment["start_ns"], segment["end_ns"]
            label = segment["category"]
            parts.append(
                f'<rect x="{x(a):.3f}" y="{y}" width="{x(b) - x(a):.3f}" height="24" fill="{colors[label]}"><title>{html.escape(label)}: {a / 1e9:.6f}–{b / 1e9:.6f}s; {(b - a) / 1e6:.3f}ms</title></rect>'
            )
            if x(b) - x(a) >= 34:
                parts.append(f'<text x="{(x(a) + x(b)) / 2:.3f}" y="{y + 16}" text-anchor="middle" fill="white" font-weight="bold" font-size="11">{keys[label]}</text>')
    for i, (label, color) in enumerate(colors.items()):
        column, row = i % 3, i // 3
        xx, yy = 16 + column * 418, 370 + row * 26
        parts.extend(
            [
                f'<rect x="{xx}" y="{yy - 11}" width="27" height="18" fill="{color}"/>',
                f'<text x="{xx + 13}" y="{yy + 2}" text-anchor="middle" fill="white" font-size="11">{keys[label]}</text>',
                f'<text x="{xx + 35}" y="{yy + 2}" font-size="13">{label}</text>',
            ]
        )
    parts.append(
        '<text x="16" y="512" font-size="12">01 Blue: source reads + sending/backpressure. 02 Orange: wait for verified completion. 03 Green: final bind RPC.</text>'
        '<text x="16" y="534" font-size="11">Numbered keys match bars and legend. Host intervals are not guest CPU. Overlap does not prove a critical path.</text></g></svg>'
    )
    return "\n".join(parts) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("--identities", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--svg", type=Path)
    args = parser.parse_args()
    raw = args.receipt.read_bytes()
    result = analyze(json.loads(raw), json.loads(args.identities.read_text()))
    result.update(
        source=args.receipt.name, source_sha256=hashlib.sha256(raw).hexdigest()
    )
    args.output.write_text(json.dumps(result, indent=2) + "\n")
    if args.svg:
        args.svg.write_text(timeline(result))


if __name__ == "__main__":
    main()
