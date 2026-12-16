"""Offline tests for the completed soak summary; no runner or profile is opened."""
import unittest

from soak_phase5 import WORKLOAD, cycle_checks
from soak_report import summarize
from test_soak_audit import BINARY, fixture


class Report(unittest.TestCase):
    def test_separate_warmup_backup_reload_and_ordinary_cohorts(self):
        status, rows = fixture(duration=18000, interval=300)
        status.update(workload=WORKLOAD, workload_sha256="6" * 64, ui_state_saved=True)
        status["initial_resources"]["cache_bytes"] = 0
        status["final_resources"]["cache_bytes"] = 42
        for index, row in enumerate(rows):
            row.update(cache_bytes=42, phase5_checks=list(cycle_checks(index)))
        result = summarize(status, rows, expected_digest=BINARY, expected_duration=18000)
        self.assertEqual(result["continuity"], "pass")
        self.assertEqual(result["nonaccumulation"], "bounded_sampled_steady_resources")
        self.assertEqual(result["ordinary_steady_count"], 55)
        self.assertEqual(result["backup_steady_count"], 1)
        self.assertEqual(result["reload_only_steady_count"], 3)
        self.assertEqual(result["contiguous_steady_samples"]["cache_bytes"]["p95"], 42)
        self.assertIsNone(result["backup_steady_samples"]["cache_bytes"]["p95"])
        self.assertEqual(result["missing_scheduled_slots_if_finished"], [])

    def test_resource_growth_does_not_erase_independent_continuity(self):
        status, rows = fixture(duration=7200, interval=300)
        for index, row in enumerate(rows):
            row["fds"] += index * 2
        result = summarize(status, rows, expected_duration=7200)
        self.assertEqual(result["continuity"], "pass")
        self.assertEqual(result["nonaccumulation"], "review_required")
        self.assertGreater(result["normal_steady_samples"]["fds"]["linear_change_per_day"], 0)

    def test_missing_slot_does_not_certify_reported_elapsed_time(self):
        status, rows = fixture()
        rows.pop(1)
        result = summarize(status, rows, expected_duration=10)
        self.assertEqual(result["continuity"], "fail")
        self.assertIsNone(result["actual_continuous_s"])
        self.assertEqual(result["missing_scheduled_slots_if_finished"], [2])


if __name__ == "__main__":
    unittest.main()
