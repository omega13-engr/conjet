import unittest

from compatibility.startup_observations import event_record, health_record


class StartupObservationTests(unittest.TestCase):
    def test_modern_event_identity_and_legacy_fallback(self):
        self.assertEqual(event_record({"Actor": {"ID": "modern"}, "id": "old"})["id"], "modern")
        self.assertEqual(event_record({"id": "old"})["id"], "old")
        self.assertNotIn("Actor", event_record({"Actor": {"Attributes": {"secret": "redacted"}}}))

    def test_probe_progress_changes_observation_without_health_transition(self):
        before = {"State": {"Health": {"Status": "starting", "Log": []}}}
        after = {"State": {"Health": {"Status": "starting", "Log": [
            {"Start": "1", "End": "2", "ExitCode": 1, "Output": "private payload"}]}}}
        self.assertNotEqual(health_record(before), health_record(after))
        self.assertNotIn("Output", health_record(after)["probes"][0])

    def test_probe_history_is_bounded(self):
        detail = {"State": {"Health": {"Log": [{"ExitCode": n} for n in range(9)]}}}
        self.assertEqual([row["ExitCode"] for row in health_record(detail)["probes"]], list(range(4, 9)))

    def test_optional_event_actor_and_health_may_be_null(self):
        self.assertEqual(event_record({"Actor": None, "id": "legacy"})["id"], "legacy")
        self.assertEqual(health_record({"State": {"Health": None}})["probes"], [])
