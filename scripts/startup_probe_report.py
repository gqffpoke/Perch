#!/usr/bin/env python3
"""Summarize jobs_flow release_cold_database_first_frame evidence without merging OS runs."""
import argparse
import collections
import json
import math
from pathlib import Path
import re
import statistics

MARKER = re.compile(r"^startup_span kind=(\w+) articles=(\d+) sample=(\d+) (\{.*\})$")
OBSERVED = re.compile(
    r"^(?:test \S+ \.\.\. )?(database_cache_\w+) articles=(\d+) sample=(\d+) "
    r"first_page_ms=(\S+) count_ready_ms=(\S+)$"
)

def spans(record):
    events = {}
    for event in record["events"]:
        events.setdefault(event["name"], event)

    def duration(name):
        return events[name]["duration_ns"] if name in events else None

    def boundary(name):
        return events[name]["elapsed_ns"] if name in events else None

    def delta(stop, start):
        end, begin = boundary(stop), boundary(start)
        return None if end is None or begin is None else end - begin

    def both(*values):
        return None if any(value is None for value in values) else sum(values)

    observed = record["rust_to_observed_ns"]
    flush_done = boundary("startup_first_flush")
    return {
        "spawn → Rust entry (wall clock)": record["spawn_to_rust_ns"],
        "CLI + profile path": both(duration("cli_args"), duration("profile_paths")),
        "configuration load/validate": duration("configuration_load_validate"),
        "profile lock": duration("profile_lock"),
        "SQLite handle + post-check setup": both(delta("sqlite_open_handle", "sqlite_open_begin"),
                                                   delta("sqlite_connection_ready", "sqlite_schema_checked")),
        "schema check": delta("sqlite_schema_checked", "sqlite_open_handle"),
        "migration (when required)": delta("sqlite_migration_complete", "sqlite_migration_begin"),
        "retention policy": duration("startup_privacy_reconcile"),
        "schedule reconcile": duration("startup_schedule_reconcile"),
        "initial sidebar": duration("browse_sidebar"),
        "app query + SQL prepare": both(duration("browse_app_query_prepare"), duration("browse_sql_prepare")),
        "SQL → first matching row": duration("browse_first_match"),
        "SQL → complete prefix (inclusive)": duration("browse_first_range"),
        "membership scan (inclusive)": duration("browse_full_membership_scan"),
        "scratch writes (inside full scan)": duration("browse_scratch_writes"),
        "prefix metadata hydration (inside prefix)": duration("browse_prefix_sql_hydration"),
        "app row projection": duration("browse_app_row_projection"),
        "first draw → flush return": delta("startup_first_flush", "startup_first_draw_begin"),
        "Rust entry → observed frame (wall clock)": observed,
        "flush return → observed frame (signed wall bridge)": None if flush_done is None else observed - flush_done,
    }

def report(path):
    stage = collections.defaultdict(dict)
    observed = collections.defaultdict(dict)
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        if match := MARKER.fullmatch(line):
            kind, count, sample, value = match.groups()
            key, sample = (kind, int(count)), int(sample)
            if sample in stage[key]:
                raise ValueError(f"duplicate trace: {key}, {sample}")
            stage[key][sample] = {name: None if ns is None else ns / 1e6
                                  for name, ns in spans(json.loads(value)).items()}
        if match := OBSERVED.fullmatch(line):
            kind, count, sample, first, total = match.groups()
            key, sample = (kind, int(count)), int(sample)
            if sample in observed[key]:
                raise ValueError(f"duplicate observation: {key}, {sample}")
            observed[key][sample] = {"PTY setup + launch → first populated frame": float(first),
                                     "PTY setup + launch → confirmed count frame": float(total)}
    if not observed:
        raise ValueError(f"no observed frames in {path}")
    for key, samples in sorted(observed.items()):
        if key in stage and samples.keys() != stage[key].keys():
            raise ValueError(f"partial trace set: {key}")
        values = collections.defaultdict(list)
        absent = set()
        for sample, timings in sorted(samples.items()):
            for name, value in (timings | stage.get(key, {}).get(sample, {})).items():
                if value is None:
                    absent.add(name)
                else:
                    values[name].append(value)
        print(f"\n### {key[0]}, {key[1]:,} articles, n={len(samples)}")
        print("| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |")
        print("|---|---:|---:|")
        for name, durations in values.items():
            ordered = sorted(durations)
            p95 = f"{ordered[math.ceil(.95 * len(ordered)) - 1]:.3f}" if len(ordered) >= 20 else "—"
            print(f"| {name} | {ordered[0]:.3f} / {statistics.median(ordered):.3f} / {ordered[-1]:.3f} | {p95} |")
        for missing in sorted(absent.difference(values)):
            print(f"| {missing} | not recorded | — |")

def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("paths", nargs="+", type=Path)
    for path in cli.parse_args().paths:
        print(f"\n## {path.name}")
        report(path)

if __name__ == "__main__":
    main()
