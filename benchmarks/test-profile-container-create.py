import importlib.util
import json
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "create", Path(__file__).with_name("profile-container-create.py")
)
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)


def span(a, b, depth, stage, kind="span"):
    return {"start_ns": a, "end_ns": b, "depth": depth, "stage": stage, "kind": kind}


class CreateProfileTests(unittest.TestCase):
    def test_stream_io_requires_exact_unique_request_and_complete_counters(self):
        import copy
        wire = "a" * 32
        operations = [{"kind": "aggregate", "stage": stage, "bytes": 100,
                       "count": 2, "failed": 0}
                      for stage in ("stream_source_read", "stream_socket_write")]
        pages = [{"domain": "host", "subject": "stream-request:" + wire,
                  "host_parent": 2, "profile": {"rows": operations}}]
        request = {"request": "b" * 32 + ":" + wire, "nested_work": [
            {"kind": "aggregate", "stage": "stream_compressed_read", "bytes": 100}]}
        result = m.correlate_stream_io(pages, [request], 1, {2: [2, 1]})
        self.assertEqual(result[0]["guest_request"], request["request"])
        self.assertEqual(m.correlate_stream_io(pages, [], 3, {2: [2, 1]}), [])
        for requests in ([], [request, {"request": "c" * 32 + ":" + wire}]):
            with self.assertRaisesRegex(ValueError, "missing/ambiguous"):
                m.correlate_stream_io(pages, requests, 1, {2: [2, 1]})
        for key in ("bytes", "count", "failed"):
            bad = copy.deepcopy(pages)
            bad[0]["profile"]["rows"][0][key] += 1
            with self.assertRaisesRegex(ValueError, "counts differ"):
                m.correlate_stream_io(bad, [request], 1, {2: [2, 1]})
        bad_request = copy.deepcopy(request)
        bad_request["nested_work"][0]["bytes"] += 1
        with self.assertRaisesRegex(ValueError, "host/guest bytes differ"):
            m.correlate_stream_io(pages, [bad_request], 1, {2: [2, 1]})
        pages[0]["profile"]["rows"].pop()
        with self.assertRaisesRegex(ValueError, "missing stream I/O"):
            m.correlate_stream_io(pages, [request], 1, {2: [2, 1]})

    def test_timeline_keys_and_caption_match_rendered_segments(self):
        import xml.etree.ElementTree as ET
        result = {"schedule": {"host_owner_envelope_ns": 300}, "containers": [{
            "image_label": "example", "container_id": "abc", "owner_elapsed_ns": 300,
            "host_segments_relative_to_first_owner_ns": [
                {"start_ns": 0, "end_ns": 100, "category": "stream_payload_send"},
                {"start_ns": 100, "end_ns": 200, "category": "stream_verified_ack"},
                {"start_ns": 200, "end_ns": 300, "category": "guest_layer_finalize"}]}]}
        svg = m.timeline(result, caption="candidate <checked>")
        root = ET.fromstring(svg)
        ns = {"s": "http://www.w3.org/2000/svg"}
        bars = [r for r in root.findall('.//s:rect', ns) if r.find('s:title', ns) is not None]
        self.assertEqual([b.attrib['fill'] for b in bars], ['#0072B2', '#D55E00', '#228833'])
        texts = [t.text for t in root.findall('.//s:text', ns)]
        for key in ['01', '02', '03']:
            self.assertEqual(texts.count(key), 2)  # one on bar, one in legend
        self.assertIn('candidate &lt;checked&gt;', svg)
        self.assertIn('source reads + sending/backpressure', svg)

    def test_exclusive_not_nested_sum(self):
        totals, _ = m.partition(
            [span(1, 9, 1, "rpc"), span(3, 5, 2, "drain")], 0, 10, lambda r: r["stage"]
        )
        self.assertEqual(totals, {"unattributed": 2, "rpc": 6, "drain": 2})

    def test_streaming_overlap_is_partitioned_once(self):
        totals, _ = m.partition([
            span(0, 20, 1, "streamed_transfer_preparation"),
            span(2, 14, 2, "stream_payload_send"),
            span(14, 20, 2, "stream_verified_ack"),
        ], 0, 20, lambda r: r["stage"])
        self.assertEqual(totals, {"streamed_transfer_preparation": 2,
                                  "stream_payload_send": 12, "stream_verified_ack": 6})
        self.assertEqual(sum(totals.values()), 20)

    def test_aggregate_envelope_does_not_fill_wall(self):
        totals, _ = m.partition(
            [span(0, 100, 2, "hash", "aggregate")], 0, 100, lambda r: r["stage"]
        )
        self.assertEqual(totals, {"unattributed": 100})

    def test_ambiguous_siblings_rejected(self):
        with self.assertRaises(ValueError):
            m.partition(
                [span(0, 7, 1, "a"), span(5, 10, 1, "b")], 0, 10, lambda r: r["stage"]
            )

    def test_concurrency_and_idle_gap(self):
        result = m.concurrency([(0, 5), (2, 7), (9, 10)])
        self.assertEqual(result["coverage_by_active_creates_ns"], {0: 2, 1: 5, 2: 3})
        self.assertEqual(result["max_active"], 2)

    def test_parent_graph_not_timestamp_guess(self):
        self.assertEqual(
            m.lineage(3, {1: {"parent_span_id": None}, 3: {"parent_span_id": 1}}),
            [3, 1],
        )
        with self.assertRaises(ValueError):
            m.lineage(1, {1: {"parent_span_id": 2}, 2: {"parent_span_id": 1}})

    def test_upload_phase_timeline_renders_retained_diagnostic(self):
        root = Path(__file__).resolve().parents[1] / "docs/qa"
        identities = json.loads((root / "startup-profile/container-create/identities.json").read_text())
        receipt = json.loads((root / "layer-transfer-preparation/cp002/unique-diagnostic.json").read_text())
        result = m.analyze(receipt, identities)
        svg = m.timeline(result, maximum=2 * result["schedule"]["host_owner_envelope_ns"])
        with self.assertRaises(ValueError):
            m.timeline(result, maximum=1)
        for stage in ("layer_source_read", "upload_staging_ack", "upload_payload_write", "upload_completion_ack"):
            self.assertIn(stage, svg)
        for row in result["containers"]:
            self.assertEqual(sum(row["host_exclusive_coverage_ns"].values()), row["owner_elapsed_ns"])

    def test_creation_client_correlation_and_duration_are_required(self):
        root = Path(__file__).resolve().parents[1] / "docs/qa/startup-profile"
        identities = json.loads((root / "container-create/identities.json").read_text())
        data = json.loads((root / "live/receipts/shared-1-detail.json").read_text())
        original = m.analyze(data, identities)
        comparison = data['startup_comparison']
        comparison['measurement'] = 'creation-only'
        comparison['client_latency_scope'] = 'independent observer clock'
        cold = next(row for row in comparison['samples'] if row['scenario'] == 'first-use')
        with self.assertRaisesRegex(ValueError, 'correlation incomplete'):
            m.analyze(data, identities)
        cold['client_requests'] = [
            {'container_id': row['container_id'], 'client_start_ns': 0,
             'client_end_ns': row['owner_elapsed_ns'] + 100,
             'client_elapsed_ns': row['owner_elapsed_ns'] + 100}
            for row in original['containers']]
        result = m.analyze(data, identities)
        self.assertEqual(result['schedule']['host_owner_envelope_ns'], original['schedule']['host_owner_envelope_ns'])
        self.assertTrue(all(row['client_elapsed_minus_owner_ns'] == 100 for row in result['containers']))
        cold['client_requests'][0]['client_elapsed_ns'] = -1
        with self.assertRaisesRegex(ValueError, 'invalid client duration'):
            m.analyze(data, identities)

    def test_timing_only_reuse_requires_bindings_and_complete_trace(self):
        root = Path(__file__).resolve().parents[1] / 'docs/qa'
        data = json.loads((root / 'container-creation-acceleration/cc005/failed-restart-analyzer.json').read_text())
        identities = json.loads((root / 'streamed-layer-preparation/identities.json').read_text())
        # The retained run stays failed. This copy tests the new validator only.
        with self.assertRaisesRegex(ValueError, 'fixture not qualified'):
            m.analyze(data, identities)
        data['passed'] = True
        self.assertTrue(m.analyze(data, identities)['timing_only_reuse'])
        with self.assertRaisesRegex(ValueError, 'missing host or guest detail'):
            m.detail.analyze(data)
        binding = next(iter(data['creation_bindings']))
        value = data['creation_bindings'].pop(binding)
        with self.assertRaisesRegex(ValueError, 'identity lacks'):
            m.analyze(data, identities)
        data['creation_bindings'][binding] = value
        data['startup_trace_footers'][0]['dropped'] = 1
        with self.assertRaisesRegex(ValueError, 'trace loss'):
            m.analyze(data, identities)

    def test_subsecond_timeline_has_visible_units_and_endpoint(self):
        result = {'schedule': {'host_owner_envelope_ns': 100_000_000}, 'containers': []}
        svg = m.timeline(result, maximum=500_000_000)
        self.assertIn('>50ms</text>', svg)
        self.assertIn('>500ms</text>', svg)
        self.assertNotIn('>20s</text>', svg)

    def test_guest_memory_sampling_loss_is_explicit(self):
        root = Path(__file__).resolve().parents[1] / "docs/qa/startup-profile/live/receipts"
        data = json.loads((root / "shared-1-detail.json").read_text())
        page = next(record["profile"] for record in data["startup_profiles"]
                    if record["domain"] == "guest" and any(row["kind"] == "sample" for row in record["profile"]["rows"]))
        row = next(row for row in page["rows"] if row["kind"] == "sample")
        row["memory"] = {"global.Cached": 4096, "launch_service.RssAnon": 1024}
        result = m.detail.analyze(data)
        self.assertEqual(result["guest_memory_peak_bytes"], row["memory"])
        request = page["metadata"]["request"]
        for record in data["startup_profiles"]:
            profile = record["profile"]
            if record["domain"] == "guest" and profile["metadata"]["request"] == request:
                profile["metadata"]["memory_sample_errors"] = 1
        with self.assertRaisesRegex(ValueError, "memory sampling error"):
            m.detail.analyze(data)

    def test_retained_receipts_and_identity_failure(self):
        root = Path(__file__).resolve().parents[1] / "docs/qa/startup-profile"
        identities = json.loads((root / "container-create/identities.json").read_text())
        receipts = sorted((root / "live/receipts").glob("*detail.json"))
        receipts = [p for p in receipts if not p.name.startswith("excluded")]
        self.assertEqual(len(receipts), 6)
        for path in receipts:
            data = json.loads(path.read_text())
            result = m.analyze(data, identities)
            self.assertEqual(len(result["containers"]), 4)
            self.assertTrue(result["missing_api_entry_response_timeline"])
            self.assertFalse(result["critical_path_inferred"])
            self.assertEqual(result["schedule"]["max_active"], 2)
            for container in result["containers"]:
                self.assertEqual(
                    sum(container["host_exclusive_coverage_ns"].values()),
                    container["owner_elapsed_ns"],
                )
                self.assertEqual(
                    sum(container["guest_exclusive_coverage_ns"].values()),
                    container["guest_request_union_ns"],
                )
            if path.name == "shared-1-detail.json":
                self.assertEqual(
                    result["containers"][0]["image_label"], "pgvector/pgvector:pg18"
                )
                self.assertEqual(
                    result["containers"][0]["owner_elapsed_ns"], 10448041834
                )
                with self.assertRaises(ValueError):
                    m.analyze(data, {})


if __name__ == "__main__":
    unittest.main()
