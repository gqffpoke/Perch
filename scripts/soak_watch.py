#!/usr/bin/env python3
"""Read-only audit of an isolated Linux/WSL release soak and its live process identities."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

from soak_audit import assess, load


def ticks(path: Path) -> int:
    return int(path.read_text(encoding="utf-8").rsplit(")", 1)[1].split()[19])


def inspect(root: Path, digest: str, duration: int) -> dict:
    # A normal stop can happen during this observer's read. Allow the final
    # heartbeat to replace a running one, but never infer continuity from PID alone.
    for attempt in range(2):
        state, rows = load(root)
        result = assess(state, rows, expected_digest=digest, require_duration=duration)
        try:
            if state["state"] == "running":
                identity = state["identity"]
                if Path("/proc/sys/kernel/random/boot_id").read_text().strip() != identity["boot_id"]:
                    raise ValueError("recorded boot identity is no longer live")
                for kind in ("runner", "tui"):
                    proc = Path("/proc") / str(identity[f"{kind}_pid"])
                    if ticks(proc / "stat") != identity[f"{kind}_start_ticks"]:
                        raise ValueError(f"{kind} was replaced or its PID was recycled")
                binary = Path("/proc") / str(identity["tui_pid"]) / "exe"
                result["live_identity_verified"] = True
            else:
                binary = root / "perch-under-test"
                result["live_identity_verified"] = False
            with binary.open("rb") as file:
                if hashlib.file_digest(file, "sha256").hexdigest() != result["binary_sha256"]:
                    raise ValueError("candidate executable bytes differ from the log")
            result.update(first_at=state["started_utc"], target_at=state.get("target_utc"),
                          last_at=state.get("last_cycle_utc"), inspected_processes=state.get("identity"),
                          runner_state=state["state"], reported_errors=state.get("errors", [])[-3:],
                          integrity=state.get("integrity"), exit_code=state.get("exit_code"),
                          terminal_restore_seen=state.get("terminal_restore_seen"),
                          termios_restored=state.get("termios_restored"),
                          ui_state_saved=state.get("ui_state_saved"))
            return result
        except (OSError, KeyError, ValueError) as error:
            after, _rows = load(root)
            if attempt == 0 and after["state"] != state["state"]:
                continue
            result["outcome"] = "fail"
            result["live_identity_verified"] = False
            result["problems"].append(str(error))
            return result
    raise RuntimeError("could not assess the stable heartbeat")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--duration", default=604800, type=int)
    args = parser.parse_args()
    try:
        result = inspect(args.root, args.sha256, args.duration)
    except (OSError, ValueError, KeyError, RuntimeError) as error:
        result = {"outcome": "invalid_evidence", "error": str(error)}
    print(json.dumps(result, indent=2))
    return 0 if result["outcome"] in ("pass", "running") else 1


if __name__ == "__main__":
    raise SystemExit(main())
