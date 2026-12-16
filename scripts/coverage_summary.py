#!/usr/bin/env python3
"""Summarize instrumented Perch workspace lines from LLVM's JSON export."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re


def metric(files, pattern, target, scope):
    chosen = [(path, lines) for path, lines in files.items() if re.search(pattern, path)]
    total = sum(lines["count"] for _, lines in chosen)
    covered = sum(lines["covered"] for _, lines in chosen)
    pct = covered / total * 100 if total else None
    return {"scope": scope, "files": len(chosen), "covered": covered, "total": total,
            "percent": round(pct, 2) if pct is not None else None, "effort_target": target,
            "effort_target_met": pct >= target if pct is not None else None}


def summarize(result):
    files = {}
    for item in result["data"]:
        for source in item["files"]:
            name = source["filename"].replace("\\", "/")
            match = re.search(r"(?:^|/)(crates/perch(?:-[a-z]+)?/src/.+\.rs)$", name)
            if not match or "/tests/" in name or name.endswith(("/tests.rs", "_tests.rs")):
                continue
            lines = source["summary"]["lines"]
            path = match.group(1)
            if path in files and files[path] != lines:
                raise ValueError(f"incompatible duplicate file: {path}")
            files[path] = lines
    if not files:
        raise ValueError("LLVM export contained no workspace src files")
    return [
        metric(files, r".*", 80, "Workspace src (instrumented platform)"),
        metric(files, r"/perch-core/", 90, "Core"),
        metric(files, r"/perch-core/src/(?:identity\.rs|rules\.rs|search/)|/perch-storage/src/query(?:\.rs|/)",
               95, "Search, rule and identity code"),
        metric(files, r"^crates/(?:perch-app|perch)/src/", 85, "Application services and composition"),
        metric(files, r"/perch-storage/", 85, "Storage Rust code"),
        metric(files, r"/perch-tui/src/(?:actions|input|keys|state|timing)\.rs$", 85, "TUI transitions"),
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("export", type=Path)
    args = parser.parse_args()
    rows = summarize(json.loads(args.export.read_text(encoding="utf-8")))
    print("Instrumented workspace src lines; ignores separate test files, not inline test modules.")
    print("SQL migrations and uncompiled platform paths are not represented.")
    print("| Scope | Lines covered | Coverage | Effort target |")
    print("|---|---:|---:|---:|")
    for record in rows:
        pct = record["percent"]
        text = "n/a" if pct is None else f"{pct:.2f}%"
        print(f"| {record['scope']} | {record['covered']}/{record['total']} | "
              f"{text} | {record['effort_target']}% |")


if __name__ == "__main__":
    main()
