#!/usr/bin/env python3
"""Summarize an existing Perch soak for the final verdict, without changing it."""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import statistics
from pathlib import Path

from soak_audit import assess, load

METRICS = (
    "rss_kib", "peak_rss_kib", "cpu_s", "cpu_pct_of_one_core", "threads", "fds",
    "db_bytes", "wal_bytes", "temp_bytes", "cache_bytes", "profile_bytes",
    "cycle_ms", "stories",
)
DAY = 86400
BACKUP = "isolated_backup_restore"
RELOAD = "applied_offline"


def numeric(value):
    return value if type(value) in (float, int) and math.isfinite(value) else None


def metrics(rows):
    """Observed points only; empty cohorts are not converted into zero values."""
    values = {}
    for key in METRICS:
        points = [(numeric(row.get("elapsed_s")), numeric(row.get(key))) for row in rows]
        points = [(x, y) for x, y in points if x is not None and y is not None]
        if not points:
            continue
        xs, ys = zip(*points)
        mid = max(1, len(ys) // 2)
        ordered = sorted(ys)
        cx, cy = statistics.fmean(xs), statistics.fmean(ys)
        span = sum((x - cx) ** 2 for x in xs)
        slope = sum((x - cx) * (y - cy) for x, y in points) / span * DAY if span else None
        values[key] = {
            "samples": len(ys),
            "first": ys[0],
            "early_median": statistics.median(ys[:mid]),
            "late_median": statistics.median(ys[mid:]) if mid < len(ys) else None,
            "p95": ordered[math.ceil(.95 * len(ordered)) - 1] if len(ys) >= 20 else None,
            "max": ordered[-1],
            "last": ys[-1],
            "linear_change_per_day": round(slope, 6) if slope is not None else None,
        }
    return values


def summarize(state, rows, *, expected_digest=None, expected_duration=604800):
    audit = assess(state, rows, expected_digest=expected_digest, require_duration=expected_duration)
    valid = [row for row in rows if row.get("result", "ok") == "ok"]
    plateau = []
    final_stories = valid[-1]["stories"] if valid else None
    for row in reversed(rows):
        if row.get("result", "ok") != "ok" or row.get("stories") != final_stories:
            break
        plateau.append(row)
    plateau.reverse()
    warming = [row for row in valid if not plateau or row["elapsed_s"] < plateau[0]["elapsed_s"]]
    ordinary = [row for row in plateau if not {BACKUP, RELOAD}.intersection(row.get("phase5_checks", []))]
    reloads = [row for row in plateau if RELOAD in row.get("phase5_checks", []) and BACKUP not in row["phase5_checks"]]
    restores = [row for row in plateau if BACKUP in row.get("phase5_checks", [])]
    levels = audit["resources"]
    flags = levels.get("review_flags", [])
    continuous_issues = [message for message in audit["problems"] if message not in flags]
    recorded_clock_issues = [message for message in continuous_issues
                             if re.search(r"clock|monotonic|suspend|missed wall", message, re.I)]
    fault_rows = sum(row.get("result", "ok") != "ok" for row in rows)
    recorded_slots = {row["cycle"] for row in rows}
    expected_slots = audit["expected_fixed_cycles"]
    is_final = state["state"] in ("duration_completed", "completed_with_failures")
    continuity = ("fail" if continuous_issues else "running" if state["state"] == "running"
                  else "insufficient_evidence" if audit["schema_version"] == 1 else "pass")
    if len(plateau) < 20:
        nonaccumulation = "insufficient_constant_workload"
    elif flags:
        nonaccumulation = "review_required"
    elif not is_final:
        nonaccumulation = "provisional_bounded_samples"
    elif continuity != "pass":
        nonaccumulation = "bounded_samples_without_complete_evidence"
    else:
        nonaccumulation = "bounded_sampled_steady_resources"
    return {
        "workload": audit["workload"],
        "schema_version": audit["schema_version"],
        "binary_sha256": audit["binary_sha256"],
        "started_utc": state["started_utc"],
        "planned_end_utc": state.get("target_utc"),
        "observed_end_utc": state.get("ended_utc"),
        "actual_continuous_s": state.get("elapsed_s") if is_final and continuity == "pass" else None,
        "reported_elapsed_s": state.get("elapsed_s"),
        "state": state["state"],
        "continuity": continuity,
        "continuity_issues": continuous_issues,
        "expected_slots": expected_slots,
        "attempted_slots": len(rows),
        "successful_slots": audit["observed_successes"],
        "failed_slots_recorded": fault_rows,
        "total_errors_recorded": audit["errors_reported"],
        "errors_are_lower_bound": audit["errors_are_lower_bound"],
        "missing_scheduled_slots_if_finished": (
            sorted(set(range(1, expected_slots + 1)) - recorded_slots) if is_final else None
        ),
        "recorded_clock_issues": recorded_clock_issues,
        "old_format_evidence_limits": audit["evidence_limits"],
        "nonaccumulation": nonaccumulation,
        "resource_review_flags": flags,
        "ordinary_steady_count": len(ordinary),
        "backup_steady_count": len(restores),
        "reload_only_steady_count": len(reloads),
        "last_steady_story_count": final_stories,
        "start_resources": state.get("initial_resources"),
        "final_resources": state.get("final_resources"),
        "whole_sampled_run": metrics(valid),
        "growth_and_nonplateau_samples": metrics(warming),
        "contiguous_steady_samples": metrics(plateau),
        "normal_steady_samples": metrics(ordinary),
        "backup_steady_samples": metrics(restores),
        "reload_only_steady_samples": metrics(reloads),
        "sqlite_integrity": state.get("integrity"),
        "exit_code": state.get("exit_code"),
        "alternate_screen_restored": state.get("terminal_restore_seen"),
        "termios_restored": state.get("termios_restored"),
        "ui_state_saved": state.get("ui_state_saved"),
        "interpretation": (
            "Resource trends describe observed points, not an assertion that there is no leak. "
            "The OS peak RSS is recorded; other maxima and p95 are sampled. "
            "Elapsed time for failed or legacy runs is reported separately, not certified continuity. "
            "CPU seconds are cumulative; use one-core percentages for utilization. "
            "Each generation must be assessed separately with the original executable."
        ),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--verify-binary", type=Path, required=True)
    parser.add_argument("--duration", type=int, default=604800)
    args = parser.parse_args()
    try:
        with args.verify_binary.open("rb") as file:
            if hashlib.file_digest(file, "sha256").hexdigest() != args.sha256:
                raise ValueError("provided binary does not match the expected SHA-256")
        state, rows = load(args.root)
        result = summarize(state, rows, expected_digest=args.sha256, expected_duration=args.duration)
        print(json.dumps(result, indent=2))
        return 0 if result["continuity"] in ("pass", "running", "insufficient_evidence") else 1
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(json.dumps({"continuity": "invalid_evidence", "error": str(error)}, indent=2))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
