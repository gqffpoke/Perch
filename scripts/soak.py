#!/usr/bin/env python3
"""Opt-in real-time, isolated Linux/WSL soak for a built Perch binary.

No real feeds, notification destinations, credentials or existing profiles.
Example: python3 scripts/soak.py --binary target/linux/release/perch \
  --root /tmp/perch-soak-new --duration-seconds 604800 --interval-seconds 300
"""
from __future__ import annotations

import argparse
import datetime as dt
import errno
import fcntl
import hashlib
import http.server
import json
import os
import pathlib
import pty
import select
import shutil
import signal
import stat
import struct
import subprocess
import termios
import threading
import time

from soak_audit import assess, clock, clock_issue, deadline_slop, expected_cycles, load
import soak_phase5

MIB = 1024 * 1024
PROFILE_LIMIT = 512 * MIB
MIN_FREE = 1024 * MIB


def iso(wall: float | None = None) -> str:
    return (dt.datetime.now(dt.timezone.utc) if wall is None else
            dt.datetime.fromtimestamp(wall, dt.timezone.utc)).isoformat()


def clocks() -> dict:
    # Sample consecutively. CLOCK_BOOTTIME advances across suspend on Linux,
    # unlike CLOCK_MONOTONIC. Refuse to certify a run without all three clocks.
    return {"wall_s": time.time(), "monotonic_s": time.monotonic(),
            "boottime_s": time.clock_gettime(time.CLOCK_BOOTTIME)}


def proc_fields(pid: int) -> list[str]:
    # Process names in parentheses may contain spaces or parentheses.
    return pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()


def identity(pid: int) -> dict:
    return {"boot_id": pathlib.Path("/proc/sys/kernel/random/boot_id").read_text().strip(),
            "runner_pid": os.getpid(), "runner_start_ticks": int(proc_fields(os.getpid())[19]),
            "tui_pid": pid, "tui_start_ticks": int(proc_fields(pid)[19])}


def atomic_json(path: pathlib.Path, state: dict) -> None:
    staged = path.with_name(path.name + ".tmp")
    with staged.open("w", encoding="utf-8") as output:
        json.dump(state, output, ensure_ascii=False, indent=2)
        output.write("\n")
        output.flush()
        os.fsync(output.fileno())
    os.replace(staged, path)
    parent = os.open(path.parent, os.O_DIRECTORY)
    try:
        os.fsync(parent)
    finally:
        os.close(parent)


def read_proc(pid: int) -> dict:
    status = {}
    for row in pathlib.Path(f"/proc/{pid}/status").read_text().splitlines():
        key, _, value = row.partition(":")
        if key in ("VmRSS", "VmHWM", "Threads"):
            status[key] = int(value.split()[0])
    status["fds"] = len(list(pathlib.Path(f"/proc/{pid}/fd").iterdir()))
    fields = proc_fields(pid)
    return {"rss_kib": status["VmRSS"], "peak_rss_kib": status["VmHWM"],
            "threads": status["Threads"], "fds": status["fds"],
            "cpu_s": (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")}


def profile_bytes(path: pathlib.Path) -> int:
    total = 0
    for file in path.rglob("*"):
        try:
            info = file.lstat()
        except FileNotFoundError:
            # SQLite or an atomic state save can unlink a staged file mid-scan.
            continue
        if stat.S_ISREG(info.st_mode):
            total += info.st_size
    return total


def resource_sample(pid: int, data: pathlib.Path, temporary: pathlib.Path, stories: int) -> dict:
    def size(path):
        try:
            return path.stat().st_size
        except FileNotFoundError:
            return 0
    return {**read_proc(pid), "db_bytes": size(data / "perch.db"),
            "wal_bytes": size(data / "perch.db-wal"), "temp_bytes": profile_bytes(temporary),
            "cache_bytes": profile_bytes(data / "cache"),
            "profile_bytes": profile_bytes(data), "stories": stories}


def environment(home: pathlib.Path, temporary: pathlib.Path) -> dict:
    safe = {key: value for key, value in os.environ.items()
            if not key.startswith(("PERCH_", "XDG_", "DBUS_")) and not key.lower().endswith("_proxy")}
    for key in ("DISPLAY", "WAYLAND_DISPLAY", "BROWSER", "EDITOR", "VISUAL", "SSH_AUTH_SOCK"):
        safe.pop(key, None)
    safe.update(HOME=str(home), TMPDIR=str(temporary), TEMP=str(temporary),
                TMP=str(temporary), NO_PROXY="127.0.0.1,localhost")
    safe["TERM"] = "xterm-256color"
    safe["LANG"] = "C.UTF-8"
    return safe


class Feed(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, _fmt, *_args):
        return

    def do_GET(self):
        beta = self.path == "/beta" and self.server.extended
        if self.path != "/feed" and not beta:
            self.send_error(404)
            return
        if beta and self.headers.get("Authorization") != f"Bearer {soak_phase5.DUMMY_TOKEN}":
            self.send_error(401)
            return
        number = 1 if beta else self.server.edition
        etag = '"beta-constant"' if beta else f'"edition-{number}"'
        if self.headers.get("If-None-Match") == etag:
            self.send_response(304)
            self.send_header("ETag", etag)
            self.end_headers()
            return
        base = f"http://127.0.0.1:{self.server.server_port}"
        if beta:
            items = (f"<item><guid>beta-1</guid><title>BETA Ceramic Star</title><link>{base}/beta/item</link>"
                     "<description>dummy authenticated body must not persist</description></item>")
        else:
            prefix = "ALPHA" if self.server.extended else "Perch soak"
            items = "".join(
                f"<item><guid>test-{i}</guid><title>銀河 · {prefix} headline {i}</title>"
                f"<link>{base}/article/{i}</link><description>日本語の人工フィード</description></item>"
                for i in range(max(1, number - 3), number + 1)
            )
        body = (f'<?xml version="1.0" encoding="utf-8"?><rss version="2.0">'
                f"<channel><title>Perch Soak Fixture</title><description>Local only</description>"
                f"<link>{base}/</link>{items}</channel></rss>").encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/rss+xml; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("ETag", etag)
        self.end_headers()
        self.wfile.write(body)


def exercise(args) -> int:
    source = args.binary.resolve(strict=True)
    root = args.root.absolute()
    # Refuse any existing directory, even if it looks like earlier test state.
    root.mkdir(mode=0o700, parents=False, exist_ok=False)
    binary = root / "perch-under-test"
    shutil.copyfile(source, binary)
    binary.chmod(0o500)
    def hash_file(path: pathlib.Path) -> str:
        with path.open("rb") as file:
            return hashlib.file_digest(file, "sha256").hexdigest()

    digest = hash_file(binary)
    runner_sha = hash_file(pathlib.Path(__file__))
    audit_sha = hash_file(pathlib.Path(__file__).with_name("soak_audit.py"))
    if args.expect_sha256 and digest != args.expect_sha256:
        raise ValueError("refusing to run unexpected executable SHA-256")
    config, data, home, temporary = [root / n for n in ("config", "data", "home", "tmp")]
    for sub in (config, data, home, temporary):
        sub.mkdir(mode=0o700)
    config_text = (
        'schema_version = 1\n[network.proxy]\nmode = "off"\n'
        '[general]\nremember_ui = true\n'
        # This workload checks that only the batch/Undo pair changes unread
        # state, including across five-minute pauses after keyboard navigation.
        '[ui.articles]\nauto_mark_read = false\n'
        '[refresh]\nstartup = false\ninterval = "manual"\n'
        '[storage]\nretention = "unlimited"\n'
        '[notifications]\nenabled = false\n'
    )
    env = environment(home, temporary)
    base = [str(binary), "--config-dir", str(config), "--data-dir", str(data)]
    format_args = ["--format", "json", "--non-interactive"]

    def raw(*command):
        prefix = [str(binary)] if command[0] == "--config-dir" else base
        return subprocess.run(prefix + format_args + list(command), cwd=root, env=env,
                              capture_output=True, text=True, encoding="utf-8", timeout=15)

    def call(*command):
        result = raw(*command)
        if result.returncode:
            raise RuntimeError(f"CLI {command[0]} exit {result.returncode}: {result.stderr[:256]}")
        return json.loads(result.stdout)

    extended = args.workload == soak_phase5.WORKLOAD
    feed = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Feed)
    feed.edition = 1
    feed.extended = extended
    origin = f"http://127.0.0.1:{feed.server_port}"
    if extended:
        config_text = soak_phase5.prepare(config, config_text, origin)
        env["PERCH_SOAK_DUMMY_TOKEN"] = soak_phase5.DUMMY_TOKEN
    (config / "config.toml").write_text(config_text, encoding="utf-8")
    threading.Thread(target=feed.serve_forever, daemon=True).start()
    if extended:
        call("feed", "add", f"{origin}/feed", "--offline", "--title", soak_phase5.ALPHA_TITLE)
        call("feed", "add", f"{origin}/beta", "--offline", "--title", soak_phase5.BETA_TITLE, "--auth", "fixture")
    else:
        call("feed", "add", f"{origin}/feed", "--offline")
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 45, 160, 0, 0))
    initial_terminal = termios.tcgetattr(slave)
    proc = subprocess.Popen(base + ["tui"], cwd=root, env=env, stdin=slave, stdout=slave,
                            stderr=slave, start_new_session=True)
    os.set_blocking(master, False)
    capture = {"bytes": 0, "left_alternate": False, "entered_alternate": False,
               "seen_first_frame": False, "tail": b"", "diagnostic": b""}
    stopping = threading.Event()
    screen = soak_phase5.Screen() if extended else None
    workload = (soak_phase5.Workload(call, raw, screen, lambda data: os.write(master, data),
                                    config, data, config_text, root) if extended else None)

    def drain():
        while True:
            ready, _, _ = select.select([master], [], [], 0.2)
            if not ready:
                if proc.poll() is not None:
                    break
                continue
            try:
                chunk = os.read(master, 64 * 1024)
            except OSError as error:
                if error.errno in (errno.EIO, errno.EBADF):
                    break
                raise
            if not chunk:
                break
            capture["bytes"] += len(chunk)
            if screen is not None:
                reply = screen.feed(chunk)
                if reply:
                    try:
                        os.write(master, reply)
                    except OSError as error:
                        if error.errno in (errno.EIO, errno.EBADF):
                            break
                        raise
                capture["diagnostic"] = (capture["diagnostic"] + chunk)[-32768:]
            body = capture["tail"] + chunk
            capture["left_alternate"] |= b"\x1b[?1049l" in body
            capture["entered_alternate"] |= b"\x1b[?1049h" in body
            capture["seen_first_frame"] |= b"Feeds" in body or b"All Unread" in body
            capture["tail"] = body[-80:]

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, lambda *_: stopping.set())
    draw_deadline = time.monotonic() + 10
    while not (capture["entered_alternate"] and capture["seen_first_frame"]):
        if proc.poll() is not None or time.monotonic() >= draw_deadline or stopping.is_set():
            break
        time.sleep(0.025)
    start_clock = clocks()
    start = start_clock["monotonic_s"]
    expected = expected_cycles(args.duration_seconds, args.interval_seconds)
    state = {
        "schema_version": 2,
        "state": "running",
        "started_utc": iso(start_clock["wall_s"]),
        "start_clock": start_clock,
        "target_seconds": args.duration_seconds,
        "interval_seconds": args.interval_seconds,
        "target_utc": iso(start_clock["wall_s"] + args.duration_seconds),
        "binary_sha256": digest,
        "runner_sha256": runner_sha,
        "auditor_sha256": audit_sha,
        "expected_cycles": expected,
        "target_articles": args.target_articles,
        "identity": identity(proc.pid) if proc.poll() is None else {},
        "attempted": 0,
        "cycles": 0,
        "errors": [],
        "error_count": 0,
        "system_error_count": 0,
        "missed_wall_seconds": 0.0,
    }
    if extended:
        state["workload"] = soak_phase5.WORKLOAD
        state["workload_sha256"] = hash_file(pathlib.Path(soak_phase5.__file__))
    heartbeat = root / "status.json"
    consecutive_failures = 0
    found = 0

    def remember(error: Exception, system: bool = False):
        state["error_count"] += 1
        if system:
            state["system_error_count"] += 1
        state["errors"] = (state["errors"] + [f"{iso()}: {error}"])[-20:]

    def check_live(point: dict):
        if proc.poll() is not None:
            raise RuntimeError("TUI exited before the soak ended")
        if identity(proc.pid) != state["identity"]:
            raise RuntimeError("boot or process identity changed")
        base, current = clock(start_clock), clock(point)
        state["missed_wall_seconds"] = max(
            state["missed_wall_seconds"],
            abs((current[0] - base[0]) - (current[1] - base[1])),
            abs((current[2] - base[2]) - (current[1] - base[1])),
        )
        if issue := clock_issue(base, current):
            raise RuntimeError(issue)

    try:
        if not (capture["entered_alternate"] and capture["seen_first_frame"]):
            raise RuntimeError("TUI did not render its first frame")
        state["initial_resources"] = resource_sample(proc.pid, data, temporary, found)
        previous_cpu = (start, state["initial_resources"]["cpu_s"])
        atomic_json(heartbeat, state)
        with (root / "metrics.jsonl").open("x", encoding="utf-8") as log:
            for index in range(expected):
                due = start + index * args.interval_seconds
                if stopping.wait(max(0, due - time.monotonic())):
                    break
                begun = clocks()
                check_live(begun)
                # Do not make up missed samples by running rapidly after a gap.
                if begun["monotonic_s"] - due > deadline_slop(args.interval_seconds):
                    raise RuntimeError(f"missed the sampling deadline for cycle {index + 1}")
                fs = os.statvfs(root)
                if fs.f_bavail * fs.f_frsize < MIN_FREE or profile_bytes(root) > PROFILE_LIMIT:
                    raise RuntimeError("Stopped at the isolated resource ceiling")
                result: dict = {"cycle": index + 1, "started_clock": begun,
                                "identity": state["identity"], "result": "ok"}
                try:
                    accepted = call("update", "--all", "--background")
                    job = str(accepted["job_id"])
                    deadline = time.monotonic() + 15
                    while True:
                        status = call("job", "status", job)
                        if status["state"] not in ("queued", "running"):
                            break
                        if time.monotonic() >= deadline:
                            call("job", "cancel", job)
                            raise RuntimeError("Synthetic update did not finish within 15 s")
                        time.sleep(0.1)
                    if status["state"] != "succeeded" or status["total"] != (2 if extended else 1):
                        raise RuntimeError(f"Synthetic update has unexpected state/count: {status}")
                    observed = call("search", "銀河", "--count")["count"]
                    if observed != feed.edition:
                        raise RuntimeError(f"Expected {feed.edition} articles, got {observed}")
                    unseen = call("unread")["unread"]
                    if unseen != observed + int(extended):
                        raise RuntimeError(f"Expected all synthetic articles unread, got {unseen}")
                    if workload is not None:
                        result["phase5_checks"] = workload.run(index, observed)
                    else:
                        os.write(master, b"RjGgg")
                    found = observed + int(extended)
                    result.update(resource_sample(proc.pid, data, temporary, found))
                    feed.edition = min(feed.edition + 1, args.target_articles)
                    consecutive_failures = 0
                except Exception as error:
                    consecutive_failures += 1
                    result["result"] = "error"
                    result["error"] = str(error)[:256]
                    remember(error)
                sampled = clocks()
                elapsed = sampled["monotonic_s"] - start
                if result["result"] == "ok":
                    before_mono, before_cpu = previous_cpu
                    delta = sampled["monotonic_s"] - before_mono
                    result["cpu_pct_of_one_core"] = (
                        100 * (result["cpu_s"] - before_cpu) / delta if delta > 0 else 0
                    )
                    previous_cpu = sampled["monotonic_s"], result["cpu_s"]
                result.update(at=iso(sampled["wall_s"]), elapsed_s=elapsed, sample_clock=sampled,
                              cycle_ms=(sampled["monotonic_s"] - begun["monotonic_s"]) * 1000)
                log.write(json.dumps(result, ensure_ascii=False) + "\n")
                log.flush()
                os.fsync(log.fileno())
                state.update(attempted=index + 1, elapsed_s=elapsed,
                             last_cycle_utc=result["at"], last_clock=sampled)
                if result["result"] == "ok":
                    state["cycles"] += 1
                    state["last_sample"] = {key: result[key] for key in result
                                             if key.endswith(("_bytes", "_kib")) or
                                             key in ("threads", "fds", "cpu_s", "stories", "cpu_pct_of_one_core")}
                    state["peak_rss_kib"] = max(result["peak_rss_kib"], state.get("peak_rss_kib", 0))
                atomic_json(heartbeat, state)
                check_live(sampled)
                if consecutive_failures >= 3:
                    raise RuntimeError("three consecutive workload failures")
        stopping.wait(max(0, start + args.duration_seconds - time.monotonic()))
        state["end_clock"] = clocks()
        check_live(state["end_clock"])
        state["state"] = "interrupted" if stopping.is_set() else "duration_completed"
    except Exception as error:
        state["end_clock"] = clocks()
        state["state"] = "failed"
        remember(error, system=True)
    finally:
        try:
            state["final_resources"] = resource_sample(proc.pid, data, temporary, found)
        except (OSError, KeyError, IndexError, ValueError) as error:
            remember(error, system=True)
        if proc.poll() is None:
            try:
                os.write(master, b"\x1b")
                time.sleep(0.1)
                os.write(master, b"qy")
                proc.wait(timeout=5)
            except (OSError, subprocess.TimeoutExpired):
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=3)
        reader.join(timeout=2)
        try:
            state["termios_restored"] = termios.tcgetattr(slave) == initial_terminal
        except termios.error as error:
            state["termios_restored"] = False
            remember(error, system=True)
        os.close(slave)
        os.close(master)
        feed.shutdown()
        feed.server_close()
        end_clock = state["end_clock"]
        state["ended_utc"] = iso(end_clock["wall_s"])
        state["shutdown_utc"] = iso()
        state["elapsed_s"] = end_clock["monotonic_s"] - start
        state["terminal_restore_seen"] = capture["entered_alternate"] and capture["left_alternate"]
        state["first_frame_seen"] = capture["seen_first_frame"]
        state["exit_code"] = proc.returncode
        if workload is not None:
            state["ui_state_saved"] = workload.persisted_state()
        if state["state"] == "duration_completed":
            try:
                state["integrity"] = call("database", "check")["integrity"]
                with binary.open("rb") as file:
                    if hashlib.file_digest(file, "sha256").hexdigest() != digest:
                        raise RuntimeError("pinned executable changed during the run")
            except Exception as error:
                remember(error, system=True)
        if extended and state["error_count"]:
            (root / "failed-pty-tail.ansi").write_bytes(capture["diagnostic"])
        atomic_json(heartbeat, state)
        if state["state"] == "duration_completed":
            _, rows = load(root)
            verdict = assess(state, rows, expected_digest=digest,
                             require_duration=args.duration_seconds)
            state["audit_outcome"] = verdict["outcome"]
            state["audit_problems"] = verdict["problems"]
            if verdict["outcome"] != "pass":
                state["state"] = "completed_with_failures"
            atomic_json(heartbeat, state)
    return 0 if state["state"] == "duration_completed" else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=pathlib.Path, required=True)
    parser.add_argument("--root", type=pathlib.Path, required=True, help="must not already exist; parent must exist")
    parser.add_argument("--duration-seconds", type=int, default=7 * 24 * 60 * 60)
    parser.add_argument("--interval-seconds", type=int, default=300)
    parser.add_argument("--expect-sha256", help="pin the executable expected at startup")
    parser.add_argument("--target-articles", type=int, default=128,
                        help="grow to this article count, then repeat steady conditional requests")
    parser.add_argument("--workload", choices=("baseline", soak_phase5.WORKLOAD), default="baseline",
                        help="use the optional extended release-candidate action matrix")
    parsed = parser.parse_args()
    if not 3 <= parsed.duration_seconds <= 7 * 24 * 60 * 60 or not 1 <= parsed.interval_seconds <= 3600:
        parser.error("duration must be 3s–7 days and interval 1s–1 hour")
    if not 1 <= parsed.target_articles <= 512:
        parser.error("target article count must be 1–512")
    if parsed.expect_sha256:
        parsed.expect_sha256 = parsed.expect_sha256.lower()
        if len(parsed.expect_sha256) != 64 or any(c not in "0123456789abcdef" for c in parsed.expect_sha256):
            parser.error("expected SHA-256 must have 64 hexadecimal digits")
    raise SystemExit(exercise(parsed))
