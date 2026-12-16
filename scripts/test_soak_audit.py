"""Offline evidence fixtures for the soak gate (no sleeps, binaries, or real profiles)."""
from __future__ import annotations

import copy
import datetime as dt
import json
from pathlib import Path
import tempfile
import unittest

from soak_audit import assess, expected_cycles, load, resources
from soak_phase5 import Screen, WORKLOAD, cycle_checks


BINARY = "3" * 64
IDENTITY = dict(boot_id="fixture-boot", runner_pid=12, runner_start_ticks=100,
                tui_pid=45, tui_start_ticks=103)
BASE = 1800000000.0


def moment(offset):
    return dict(wall_s=BASE + offset, monotonic_s=100.0 + offset, boottime_s=103.0 + offset)


def iso(offset):
    return dt.datetime.fromtimestamp(BASE + offset, dt.timezone.utc).isoformat()


def sample(stories, index):
    return dict(rss_kib=9000 + stories, peak_rss_kib=9100 + stories, threads=5, fds=9,
                cpu_s=index / 40, cpu_pct_of_one_core=1.0, db_bytes=45000 + stories * 10,
                wal_bytes=0, temp_bytes=1024,
                profile_bytes=51000 + stories * 10, cycle_ms=45, stories=stories)


def fixture(duration=10, interval=2):
    rows = []
    for n in range(expected_cycles(duration, interval)):
        offset = n * interval
        end = offset + 0.2
        rows.append(dict(cycle=n + 1, at=iso(end), elapsed_s=end, started_clock=moment(offset),
                         sample_clock=moment(end), identity=copy.deepcopy(IDENTITY), result="ok",
                         **sample(min(n + 1, 2), n + 1)))
    status = dict(schema_version=2, state="duration_completed", started_utc=iso(0),
                  ended_utc=iso(duration + .1), elapsed_s=duration + .1, target_seconds=duration,
                  interval_seconds=interval, binary_sha256=BINARY, runner_sha256="4" * 64,
                  auditor_sha256="5" * 64, cycles=len(rows), expected_cycles=len(rows),
                  attempted=len(rows), start_clock=moment(0), end_clock=moment(duration + .1),
                  identity=copy.deepcopy(IDENTITY), errors=[], error_count=0, system_error_count=0,
                  missed_wall_seconds=0, exit_code=0, terminal_restore_seen=True,
                  first_frame_seen=True, termios_restored=True, integrity="ok",
                  initial_resources=sample(0, 0), final_resources=sample(2, len(rows) + 1))
    return status, rows


class Evidence(unittest.TestCase):
    def outcome(self, status, rows, expected, **kwargs):
        result = assess(status, rows, **kwargs)
        self.assertEqual(result["outcome"], expected, result)
        return result

    def test_clean_slots_and_exact_binary(self):
        status, rows = fixture()
        result = self.outcome(status, rows, "pass", expected_digest=BINARY, require_duration=10)
        self.assertEqual(result["observed_attempts"], 5)
        self.assertEqual(result["resources"]["db_bytes"]["first"], 45000)
        self.assertEqual(result["resources"]["stories"]["maximum"], 2)
        self.outcome(status, rows, "fail", expected_digest="b" * 64)
        self.outcome(status, rows, "fail", require_duration=604800)

    def test_completed_process_is_not_proof_of_continuity(self):
        for altered in ("clock", "suspended", "missing", "late", "counter_reset", "tui_restarted", "boot",
                        "short_duration", "last_overrun", "exit_code", "termios", "integrity", "error_count"):
            with self.subTest(altered=altered):
                status, rows = fixture()
                if altered == "clock":
                    rows[2]["sample_clock"]["wall_s"] += 40
                elif altered == "suspended":
                    rows[2]["sample_clock"]["boottime_s"] += 350
                elif altered == "missing":
                    rows.pop(2)
                elif altered == "late":
                    rows[2]["started_clock"] = moment(7.1)
                elif altered == "counter_reset":
                    rows[2]["cpu_s"] = 0
                elif altered == "tui_restarted":
                    rows[3]["identity"]["tui_start_ticks"] += 1
                elif altered == "boot":
                    rows[0]["identity"]["boot_id"] = "fixture-rebooted"
                elif altered == "short_duration":
                    status.update(elapsed_s=8.3, ended_utc=iso(8.3), end_clock=moment(8.3))
                elif altered == "last_overrun":
                    rows[-1].update(elapsed_s=50, at=iso(50), sample_clock=moment(50))
                    status.update(elapsed_s=50, ended_utc=iso(50), end_clock=moment(50))
                elif altered == "exit_code":
                    status["exit_code"] = 137
                elif altered == "termios":
                    status["termios_restored"] = False
                elif altered == "integrity":
                    status["integrity"] = "corrupt"
                else:
                    status["error_count"] = 1
                self.outcome(status, rows, "fail")

    def test_error_log_survives_recovered_request(self):
        status, rows = fixture()
        rows[2]["result"] = "error"
        status.update(cycles=4, error_count=1, errors=["timeout"])
        result = self.outcome(status, rows, "fail")
        self.assertEqual(result["errors_reported"], 1)

    def test_resource_growth_and_plateau_are_not_confused(self):
        status, rows = fixture(duration=7200, interval=300)
        result = self.outcome(status, rows, "pass")
        self.assertEqual(result["resources"]["non_accumulation"], "bounded_tail_samples")
        for row in rows:
            row["fds"] += row["cycle"]
        result = self.outcome(status, rows, "fail")
        self.assertTrue(any("fds" in item for item in result["resources"]["review_flags"]))
        for row in rows:
            row["stories"] = row["cycle"]
        report = resources(rows)
        self.assertEqual(report["review_flags"], [])
        self.assertEqual(report["non_accumulation"], "insufficient_constant_workload")

    def test_legacy_progress_and_finish_are_distinct(self):
        status, rows = fixture()
        status.pop("schema_version")
        result = self.outcome(status, rows, "insufficient_evidence")
        self.assertTrue(result["errors_are_lower_bound"])
        self.assertTrue(result["evidence_limits"])
        status.update(state="running", cycles=2)
        rows = rows[:2]
        self.outcome(status, rows, "running", now=BASE + 3)
        self.outcome(status, rows, "fail", now=BASE + 60)
        status["missed_wall_seconds"] = 99
        self.outcome(status, rows, "fail", now=BASE + 3)

    def test_extended_release_requires_action_evidence_and_clean_view_state(self):
        status, rows = fixture()
        status.update(workload=WORKLOAD, workload_sha256="6" * 64, ui_state_saved=True)
        status["initial_resources"]["cache_bytes"] = 0
        status["final_resources"]["cache_bytes"] = 0
        for index, row in enumerate(rows):
            row.update(cache_bytes=0, phase5_checks=list(cycle_checks(index)))
        result = self.outcome(status, rows, "pass")
        self.assertEqual(result["resources"]["cache_bytes"]["last"], 0)
        rows[0]["phase5_checks"].pop()
        self.outcome(status, rows, "fail")
        rows[0]["phase5_checks"] = list(cycle_checks(0))
        status["ui_state_saved"] = False
        self.outcome(status, rows, "fail")

    def test_fixture_screen_tracks_split_utf8_and_cursor_position(self):
        screen = Screen(40, 4)
        text = "\x1b[2J\x1b[2;3H銀河 ALPHA\x1b[3;5HReady 1/2".encode()
        for byte in text:
            screen.feed(bytes([byte]))
        self.assertIn("銀河 ALPHA", screen.snapshot())
        self.assertIn("Ready 1/2", screen.snapshot())
        self.assertEqual(screen.position("ALPHA", right=30), (8, 2))
        screen.feed(b"\x1b[3;1H\x1b[2K")
        self.assertNotIn("Ready", screen.snapshot())
        self.assertIn("ALPHA", screen.snapshot())
        self.assertEqual(screen.feed(b"\x1b[2;8H\x1b["), b"")
        self.assertEqual(screen.feed(b"6n"), b"\x1b[2;8R")

    def test_active_reader_takes_published_prefix_without_touching_it(self):
        status, rows = fixture()
        status.update(state="running", cycles=2, attempted=2)
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            path = root / "metrics.jsonl"
            (root / "status.json").write_text(json.dumps(status))
            original = "\n".join(map(json.dumps, rows[:2])) + "\n{\"unpublished\":"
            path.write_text(original)
            s, r = load(root)
            self.assertEqual(len(r), 2)
            self.outcome(s, r, "running", now=BASE + 3)
            self.assertEqual(path.read_text(), original)
            status["state"] = "duration_completed"
            (root / "status.json").write_text(json.dumps(status))
            with self.assertRaises(ValueError):
                load(root)


if __name__ == "__main__":
    unittest.main()
