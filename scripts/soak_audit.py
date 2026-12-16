#!/usr/bin/env python3
"""Read an isolated Perch soak heartbeat and its durable samples, without modifying either.

A completed schema-v2 run is accepted only from continuous fixed-slot evidence.
Legacy logs can establish failure but cannot prove process continuity or all
resource requirements. Do not substitute results across executable hashes.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import math
import pathlib
import re
import stat
import sys

from soak_phase5 import WORKLOAD, cycle_checks

MAX_LOG = 32 * 1024 * 1024
MAX_HEARTBEAT = 256 * 1024
CLOCK_SLOP = 2.0
RESOURCES = ("rss_kib", "peak_rss_kib", "threads", "fds", "cpu_s", "db_bytes",
             "wal_bytes", "temp_bytes", "profile_bytes", "cycle_ms", "stories",
             "cpu_pct_of_one_core")
IDENTITY = ("boot_id", "runner_pid", "runner_start_ticks", "tui_pid", "tui_start_ticks")


def expected_cycles(duration: int, interval: int) -> int:
    return (duration + interval - 1) // interval


def deadline_slop(interval: int) -> float:
    return max(2.0, min(30.0, interval / 10))


def number(mapping: dict, key: str) -> float:
    value = mapping.get(key)
    if type(value) not in (int, float) or not math.isfinite(value) or value < 0:
        raise ValueError(f"invalid numeric field {key}")
    return value


def integer(mapping: dict, key: str) -> int:
    value = number(mapping, key)
    if not isinstance(value, int):
        raise ValueError(f"invalid integer field {key}")
    return value


def utc_seconds(value: str) -> float:
    parsed = dt.datetime.fromisoformat(value)
    if parsed.tzinfo is None:
        raise ValueError("timestamps need an offset")
    return parsed.timestamp()


def clock(mapping: dict) -> tuple[float, float, float]:
    return (number(mapping, "wall_s"), number(mapping, "monotonic_s"),
            number(mapping, "boottime_s"))


def clock_issue(begin: tuple[float, ...], end: tuple[float, ...]) -> str | None:
    wall, mono, boot = (last - first for first, last in zip(begin, end))
    if min(wall, mono, boot) < 0:
        return "clock moved backward"
    if abs(wall - mono) > CLOCK_SLOP or abs(boot - mono) > CLOCK_SLOP:
        return "wall/monotonic/boot clocks diverged (clock adjustment or suspension)"
    return None


def file_bytes(path: pathlib.Path, maximum: int) -> bytes:
    # Audit paths are dedicated test fixtures, never user profiles.
    meta = path.lstat()
    if not stat.S_ISREG(meta.st_mode) or meta.st_size > maximum:
        raise ValueError(f"not a small regular audit file: {path.name}")
    with path.open("rb") as file:
        data = file.read(maximum + 1)
    if len(data) > maximum:
        raise ValueError(f"oversized audit file: {path.name}")
    return data


def load(root: pathlib.Path) -> tuple[dict, list[dict]]:
    state = json.loads(file_bytes(root / "status.json", MAX_HEARTBEAT))
    if not isinstance(state, dict):
        raise ValueError("heartbeat must be an object")
    running = state.get("state") == "running"
    version = state.get("schema_version", 1)
    published = integer(state, "attempted" if version == 2 else "cycles")
    path = root / "metrics.jsonl"
    if published == 0 and not path.exists() and (running or state.get("state") in ("failed", "interrupted")):
        return state, []
    data = file_bytes(path, MAX_LOG)
    lines = data.splitlines()
    if running and len(lines) >= published:
        # Stable heartbeat publishes a complete prefix. A writer may be one
        # record ahead while the next heartbeat is about to be renamed.
        lines = lines[:published]
    elif data and not data.endswith(b"\n"):
        raise ValueError("the final sample is partial")
    rows = [json.loads(line) for line in lines]
    if any(not isinstance(row, dict) for row in rows):
        raise ValueError("audit samples must be objects")
    return state, rows


def resources(rows: list[dict], initial=None, final=None) -> dict:
    valid = [r for r in rows if r.get("result", "ok") == "ok"]
    points = ([initial] if initial is not None else []) + valid + ([final] if final is not None else [])
    summaries = {}
    for key in (*RESOURCES, "cache_bytes"):
        values = [number(row, key) for row in points if key in row]
        if values:
            summaries[key] = {"first": values[0], "maximum": max(values),
                              "last": values[-1], "samples": len(values)}
    if len(valid) > 1:
        started = dt.datetime.fromisoformat(valid[0]["at"])
        elapsed = valid[-1]["elapsed_s"] - valid[0]["elapsed_s"]
        consumed = valid[-1]["cpu_s"] - valid[0]["cpu_s"]
        if elapsed > 0:
            summaries["cpu_pct_of_one_core_between_samples"] = round(100 * consumed / elapsed, 5)
        summaries["series_start"] = started.isoformat()
        summaries["series_end"] = valid[-1]["at"]
    plateau = []
    if valid:
        for row in reversed(valid):
            if row["stories"] != valid[-1]["stories"]:
                break
            plateau.append(row)
        plateau.reverse()
    # A flag is a reason for review, not a claim about causal leaks. Ignore
    # running workloads still growing. For long constant-workload runs compare
    # the early and late block medians (not a spike from one sample).
    findings = []
    if len(plateau) >= 20:
        for key, threshold in {"threads": 2, "fds": 4, "rss_kib": 16 * 1024,
                               "temp_bytes": 4 * 1024 * 1024, "db_bytes": 4 * 1024 * 1024,
                               "cache_bytes": 4 * 1024 * 1024,
                               "wal_bytes": 8 * 1024 * 1024}.items():
            if all(key in row for row in plateau):
                first = sorted(row[key] for row in plateau[:5])[2]
                last = sorted(row[key] for row in plateau[-5:])[2]
                if last - first > threshold:
                    findings.append(f"{key} grew {last - first} with a stable article count")
        early_ms = sorted(row["cycle_ms"] for row in plateau[:5])[2]
        late_ms = sorted(row["cycle_ms"] for row in plateau[-5:])[2]
        if late_ms > max(early_ms * 3, early_ms + 250):
            findings.append("median work-cycle latency increased with a stable article count")
    summaries["constant_article_samples_at_end"] = len(plateau)
    summaries["non_accumulation"] = ("review_needed" if findings else
                                      "bounded_tail_samples" if len(plateau) >= 20 else
                                      "insufficient_constant_workload")
    summaries["review_flags"] = findings
    return summaries


def assess(state: dict, rows: list[dict], *, now: float | None = None,
           expected_digest: str | None = None, require_duration: int | None = None) -> dict:
    problems = []
    missing = []
    version = state.get("schema_version", 1)
    if type(version) is not int or version not in (1, 2):
        raise ValueError("unsupported soak evidence version")
    running = state.get("state") == "running"
    finished = state.get("state") in ("duration_completed", "completed_with_failures")
    if not (running or finished):
        problems.append(f"runner state is {state.get('state')!r}")
    if state.get("state") == "completed_with_failures":
        problems.append("runner reported failures")
    duration, interval = integer(state, "target_seconds"), integer(state, "interval_seconds")
    if not 3 <= duration <= 7 * 24 * 3600 or not 1 <= interval <= 3600:
        raise ValueError("invalid soak schedule")
    if require_duration is not None and duration != require_duration:
        problems.append("planned duration does not match requested duration")
    expected = expected_cycles(duration, interval)
    digest = state.get("binary_sha256")
    if not isinstance(digest, str) or not re.fullmatch(r"[a-f0-9]{64}", digest):
        problems.append("missing or malformed executable SHA-256")
    if expected_digest is not None and expected_digest.lower() != digest:
        problems.append("executable does not match expected SHA-256")
    errors = state.get("errors")
    if not isinstance(errors, list):
        raise ValueError("errors must be an array")
    if errors:
        problems.append("runner recorded errors")
    if number(state, "missed_wall_seconds") > CLOCK_SLOP:
        problems.append("runner recorded missed wall time")
    successes = integer(state, "cycles")
    started = utc_seconds(state["started_utc"])
    grace = deadline_slop(interval)
    previous_elapsed = None
    previous_wall = None
    previous_cpu = None
    previous_stories = None
    start_clock = clock(state["start_clock"]) if version == 2 else None
    workload = state.get("workload", "baseline")
    if workload not in ("baseline", WORKLOAD):
        raise ValueError("unsupported soak workload")
    extended = workload == WORKLOAD
    if extended and version != 2:
        problems.append("extended release workload requires v2 process evidence")
    if extended:
        proof = state.get("workload_sha256")
        if not isinstance(proof, str) or not re.fullmatch(r"[a-f0-9]{64}", proof):
            problems.append("missing or malformed workload_sha256")
    identity = state.get("identity", {})
    if version == 2:
        for key in ("runner_sha256", "auditor_sha256"):
            token = state.get(key)
            if not isinstance(token, str) or not re.fullmatch(r"[a-f0-9]{64}", token):
                problems.append(f"missing or malformed {key}")
        if integer(state, "expected_cycles") != expected:
            problems.append("heartbeat expected count does not match fixed schedule")
        if set(identity) != set(IDENTITY) or any(not identity.get(key) for key in IDENTITY):
            problems.append("missing process/boot identity")
        if abs(start_clock[0] - started) > CLOCK_SLOP:
            problems.append("runner start timestamp differs from start clock")
    success_rows = 0
    observed_errors = 0
    for position, row in enumerate(rows, 1):
        cycle = integer(row, "cycle")
        elapsed = number(row, "elapsed_s")
        observed_wall = utc_seconds(row["at"])
        if cycle != position:
            problems.append(f"non-contiguous sample numbering at row {position}")
        if previous_elapsed is not None:
            mono_gap, wall_gap = elapsed - previous_elapsed, observed_wall - previous_wall
            if mono_gap <= 0 or wall_gap <= 0:
                problems.append(f"non-increasing timestamps at cycle {cycle}")
            if abs(mono_gap - wall_gap) > CLOCK_SLOP:
                problems.append(f"clock discontinuity at cycle {cycle}")
            if version == 1 and mono_gap > interval + grace:
                problems.append(f"unobserved sample interval at cycle {cycle}")
        if abs(observed_wall - started - elapsed) > CLOCK_SLOP:
            problems.append(f"elapsed and wall durations disagree at cycle {cycle}")
        previous_elapsed, previous_wall = elapsed, observed_wall
        if version == 2:
            if row.get("identity") != identity:
                problems.append(f"process identity changed at cycle {cycle}")
            begun, end = clock(row["started_clock"]), clock(row["sample_clock"])
            for point in (begun, end):
                if issue := clock_issue(start_clock, point):
                    problems.append(f"{issue} at cycle {cycle}")
            if issue := clock_issue(begun, end):
                problems.append(f"{issue} within cycle {cycle}")
            due = (cycle - 1) * interval
            if not 0 <= begun[1] - start_clock[1] - due <= grace:
                problems.append(f"sampling slot late/early at cycle {cycle}")
            if end[1] - start_clock[1] > due + interval + grace:
                problems.append(f"work exceeded its sampling interval at cycle {cycle}")
            if abs(elapsed - (end[1] - start_clock[1])) > 0.05:
                problems.append(f"sample elapsed time is inconsistent at cycle {cycle}")
            if cycle > expected:
                problems.append(f"cycle {cycle} exceeds the fixed schedule")
        if row.get("result", "ok") == "ok":
            success_rows += 1
            cpu, stories = number(row, "cpu_s"), integer(row, "stories")
            if previous_cpu is not None and (cpu < previous_cpu or stories < previous_stories):
                problems.append(f"resource counter reset at cycle {cycle}")
            previous_cpu, previous_stories = cpu, stories
            if version == 2:
                for key in RESOURCES:
                    number(row, key)
                if extended:
                    number(row, "cache_bytes")
                    if row.get("phase5_checks") != list(cycle_checks(position - 1)):
                        problems.append(f"missing extended workload evidence at cycle {cycle}")
        else:
            observed_errors += 1

    error_count = len(errors) if version == 1 else integer(state, "error_count")
    if error_count > 0 or observed_errors:
        problems.append("one or more workload iterations failed")
    if successes != success_rows:
        problems.append("heartbeat and durable successful sample count disagree")
    if version == 1:
        missing.append("legacy logs lack boot/process identity, full error count and per-sample disk telemetry")
    else:
        if len(rows) != integer(state, "attempted"):
            problems.append("heartbeat and durable attempted sample count disagree")
        if error_count != observed_errors + integer(state, "system_error_count"):
            problems.append("durable workload errors and total error count disagree")
        if not state.get("initial_resources"):
            problems.append("missing initial resource sample")
        elif extended:
            number(state["initial_resources"], "cache_bytes")
        if not running and not state.get("final_resources"):
            problems.append("missing final resource sample")
        elif not running and extended:
            number(state["final_resources"], "cache_bytes")
    if running:
        latest = previous_wall if previous_wall is not None else started
        if (dt.datetime.now(dt.timezone.utc).timestamp() if now is None else now) - latest > interval + grace:
            problems.append("running heartbeat is overdue")
    if finished:
        ended = utc_seconds(state["ended_utc"])
        elapsed = number(state, "elapsed_s")
        if elapsed < duration or ended - started < duration - CLOCK_SLOP:
            problems.append("actual continuous duration shorter than planned")
        if version == 2 and elapsed > duration + grace:
            problems.append("completion substantially exceeded the fixed schedule")
        if abs((ended - started) - elapsed) > CLOCK_SLOP:
            problems.append("completion clock and monotonic duration disagree")
        if previous_elapsed is None or not 0 <= elapsed - previous_elapsed <= interval + grace:
            problems.append("missing final observations")
        for key, value in {"exit_code": 0, "integrity": "ok", "terminal_restore_seen": True,
                           "first_frame_seen": True}.items():
            if state.get(key) != value:
                problems.append(f"final {key} did not confirm success")
        if version == 2:
            if issue := clock_issue(start_clock, clock(state["end_clock"])):
                problems.append(f"{issue} at completion")
            if state.get("termios_restored") is not True:
                problems.append("terminal flags were not restored")
            if extended and state.get("ui_state_saved") is not True:
                problems.append("the release UI did not safely persist its final view")
            if expected != len(rows):
                problems.append("missing one or more scheduled cycles")
        elif len(rows) < math.ceil(duration / (interval + grace)):
            problems.append("too few cycles to support legacy sampling interval")
    samples = resources(rows, state.get("initial_resources"), state.get("final_resources"))
    if finished and version == 2 and duration >= 3600:
        if samples["non_accumulation"] == "insufficient_constant_workload":
            missing.append("too few samples from a constant workload to assess sustained resources")
        if samples["review_flags"]:
            problems.extend(samples["review_flags"])
    outcome = "fail" if problems else ("running" if running else "insufficient_evidence" if missing else "pass")
    return {
        "outcome": outcome, "schema_version": version, "binary_sha256": digest,
        "runner_sha256": state.get("runner_sha256"), "auditor_sha256": state.get("auditor_sha256"),
        "workload": state.get("workload", "baseline"), "workload_sha256": state.get("workload_sha256"),
        "duration_seconds": duration, "interval_seconds": interval,
        "expected_fixed_cycles": expected, "observed_attempts": len(rows),
        "observed_successes": successes, "errors_reported": error_count,
        "errors_are_lower_bound": version == 1,
        "problems": list(dict.fromkeys(problems))[:40], "evidence_limits": missing,
        "resources": samples,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=pathlib.Path, required=True)
    parser.add_argument("--expect-sha256")
    parser.add_argument("--require-duration", type=int)
    parser.add_argument("--verify-binary", type=pathlib.Path)
    args = parser.parse_args()
    try:
        state, rows = load(args.root)
        result = assess(state, rows, expected_digest=args.expect_sha256,
                        require_duration=args.require_duration)
        if args.verify_binary:
            with args.verify_binary.open("rb") as file:
                valid = hashlib.file_digest(file, "sha256").hexdigest() == result["binary_sha256"]
            if not valid:
                result["outcome"] = "fail"
                result["problems"].append("provided binary SHA-256 differs from the logged tested binary")
    except (OSError, ValueError, KeyError, TypeError, OverflowError) as error:
        print(json.dumps({"outcome": "invalid_evidence", "error": str(error)}, indent=2))
        return 2
    print(json.dumps(result, indent=2))
    return 0 if result["outcome"] in ("pass", "running") else 1


if __name__ == "__main__":
    sys.exit(main())
