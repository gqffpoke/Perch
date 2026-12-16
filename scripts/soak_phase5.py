"""Bounded acceptance workload for the opt-in Linux real-time release soak.

The renderer below interprets the normal ratatui output used by this fixture.
It is not a general terminal emulator and does not parse application log files.
All browser, keyring and notification operations are disabled by the caller.
"""
from __future__ import annotations

import codecs
import json
import pathlib
import re
import tempfile
import threading
import time
import tomllib
import unicodedata

WORKLOAD = "phase5-release"
DUMMY_TOKEN = "isolated-perch-phase5-fixture-only"
ALPHA_TITLE = "Fixture Feed Alpha"
BETA_TITLE = "Fixture Feed Beta"
SAVED_ALPHA = "Soak Saved Alpha"
SAVED_BETA = "Soak Saved Beta"
RELOAD_EVERY = 12  # hourly at 5 min slots
BACKUP_EVERY = 48  # every four hours
CHECKS = (
    "prefix_and_exact_count", "search_cancel_and_replacement",
    "two_saved_searches", "two_feeds", "cli_batch_undo", "background_search_result",
    "dummy_auth_body_not_persisted",
)
RELOAD_CHECKS = ("applied_offline", "invalid_rejected", "recovered_online")
BACKUP_CHECKS = ("isolated_backup_restore",)


def cycle_checks(index: int) -> tuple[str, ...]:
    return (CHECKS + (RELOAD_CHECKS if index % RELOAD_EVERY == 0 else ())
            + (BACKUP_CHECKS if index % BACKUP_EVERY == 0 else ()))


class Screen:
    """Fixed-size terminal canvas for observing real PTY frames and targeting SGR mouse."""

    def __init__(self, width: int = 160, height: int = 45):
        self.width, self.height = width, height
        self.x = self.y = 0
        self.saved = (0, 0)
        self.cells = [[" "] * width for _ in range(height)]
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self.lock = threading.Lock()
        self.pending = ""

    def snapshot(self) -> str:
        with self.lock:
            return "\n".join("".join(row).rstrip() for row in self.cells)

    def position(self, phrase: str, *, left: int = 0, right: int = 45):
        with self.lock:
            for y, row in enumerate(self.cells):
                # Keep original display columns even when wide text precedes a label.
                padded = "".join(ch if ch else " " for ch in row[left:right])
                x = padded.find(phrase)
                if x >= 0 and x + len(phrase) <= right - left:
                    return x + left + 1, y + 1
        return None

    def _erase(self, kind: str, mode: int):
        if kind == "J":
            if mode == 2 or mode == 3:
                self.cells = [[" "] * self.width for _ in range(self.height)]
            elif mode in (0, 1):
                self._erase("K", mode)
                span = range(self.y + 1, self.height) if mode == 0 else range(self.y)
                for j in span:
                    self.cells[j] = [" "] * self.width
        elif kind == "K":
            span = range(self.x, self.width) if mode == 0 else range(self.x + 1) if mode == 1 else range(self.width)
            for j in span:
                self.cells[self.y][j] = " "
        elif kind == "X":
            for j in range(self.x, min(self.width, self.x + mode)):
                self.cells[self.y][j] = " "

    def _csi(self, payload: str, kind: str):
        if payload.startswith("?"):
            if kind == "h" and payload == "?1049":
                self.x = self.y = 0
                self._erase("J", 2)
            return
        if not re.fullmatch(r"[0-9;]*", payload):
            return
        params = [int(v) if v else 0 for v in payload.split(";")]
        step = params[0] or 1
        if kind in ("H", "f"):
            self.y = step - 1
            self.x = ((params[1] if len(params) > 1 else 0) or 1) - 1
        elif kind in ("A", "F"):
            self.y -= step
        elif kind in ("B", "E", "e"):
            self.y += step
        elif kind in ("C", "a"):
            self.x += step
        elif kind == "D":
            self.x -= step
        elif kind in ("G", "\x60"):
            self.x = step - 1
        elif kind == "d":
            self.y = step - 1
        elif kind == "s":
            self.saved = (self.x, self.y)
        elif kind == "u":
            self.x, self.y = self.saved
        elif kind in ("J", "K", "X"):
            self._erase(kind, step if kind == "X" else params[0])
        if kind in ("E", "F"):
            self.x = 0
        self.x = min(max(0, self.x), self.width - 1)
        self.y = min(max(0, self.y), self.height - 1)

    def feed(self, chunk: bytes):
        replies = bytearray()
        with self.lock:
            source = self.pending + self.decoder.decode(chunk)
            self.pending = ""
            i = 0
            while i < len(source):
                ch = source[i]
                if ch == "\x1b":
                    if i + 1 == len(source):
                        self.pending = source[i:]
                        return bytes(replies)
                    control = source[i + 1]
                    if control == "[":
                        end = i + 2
                        while end < len(source) and not "@" <= source[end] <= "~":
                            end += 1
                        if end == len(source):
                            if len(source) - i < 1024:
                                self.pending = source[i:]
                            return bytes(replies)
                        payload, final = source[i + 2:end], source[end]
                        if payload == "6" and final == "n":
                            # Crossterm requests its position on a redraw. An open PTY
                            # is not itself a terminal emulator and must answer DSR.
                            replies.extend(f"\x1b[{self.y + 1};{min(self.x + 1, self.width)}R".encode())
                        else:
                            self._csi(payload, final)
                        i = end + 1
                        continue
                    if control in ("]", "P", "_"):
                        match = re.search(r"\x07|\x1b\\", source[i + 2:])
                        if match is None:
                            if len(source) - i < 1024:
                                self.pending = source[i:]
                            return bytes(replies)
                        i += 2 + match.end()
                        continue
                    if control == "7":
                        self.saved = (self.x, self.y)
                    if control == "8":
                        self.x, self.y = self.saved
                    i += 2
                    continue
                if ch == "\r":
                    self.x = 0
                elif ch == "\n":
                    self.y = min(self.y + 1, self.height - 1)
                elif ch == "\b":
                    self.x = max(0, self.x - 1)
                elif ch == "\t":
                    self.x = min(self.width - 1, (self.x // 8 + 1) * 8)
                elif ch >= " " and ch != "\x7f":
                    if unicodedata.combining(ch):
                        column = max(0, self.x - 1)
                        self.cells[self.y][column] += ch
                    else:
                        width = 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1
                        if self.x == self.width:
                            self.x, self.y = 0, min(self.y + 1, self.height - 1)
                        self.cells[self.y][self.x] = ch
                        if width == 2 and self.x + 1 < self.width:
                            self.cells[self.y][self.x + 1] = ""
                        self.x = min(self.width, self.x + width)
                i += 1
        return bytes(replies)


def atomic_text(path: pathlib.Path, content: str):
    stage = path.with_suffix(".fixture-staged")
    stage.write_text(content, encoding="utf-8")
    stage.replace(path)


def prepare(config: pathlib.Path, base: str, origin: str) -> str:
    (config / "searches.toml").write_text(
        'schema_version = 1\n[[searches]]\nid = "alpha"\nname = "Soak Saved Alpha"\n'
        'query = "title:ALPHA"\n[[searches]]\nid = "beta"\nname = "Soak Saved Beta"\n'
        'query = "title:BETA"\n',
        encoding="utf-8",
    )
    return (base.replace("remember_ui = true", "remember_ui = true\noffline = false")
            + '\n[logging]\nlevel = "off"\n[auth.fixture]\nkind = "bearer"\n'
            + 'secret = "env:PERCH_SOAK_DUMMY_TOKEN"\n'
            + f'origins = ["{origin}"]\nstore_content = false\n')


class Workload:
    def __init__(self, call, raw, screen, write, config, data, config_text, root):
        self.call = call
        self.raw = raw
        self.screen = screen
        self.write = write
        self.config = config / "config.toml"
        self.data = data
        self.config_text = config_text
        self.root = root

    def wait(self, predicate, label: str, deadline: float = 8):
        end = time.monotonic() + deadline
        while time.monotonic() < end:
            value = predicate()
            if value:
                return value
            time.sleep(.025)
        raise RuntimeError(f"phase5 fixture did not observe {label}: {self.screen.snapshot()[:720]}")

    def view(self, heading: str, article: str, count: int):
        # A non-empty first row can satisfy the first assertion before the
        # independent rank assertion. On this intentionally tiny dataset they
        # are allowed in the same terminal frame.
        self.wait(lambda: any(heading in row[33:] for row in self.screen.snapshot().splitlines())
                  and article in self.screen.snapshot(), f"{heading} first article")
        self.wait(lambda: any(heading in row[33:] and re.search(rf"\b[1-9][0-9]*/{count}(?![0-9])", row)
                             for row in self.screen.snapshot().splitlines()), f"{heading} exact count {count}")

    def select(self, heading: str, article: str, count: int, *, title: str | None = None):
        x, y = self.wait(lambda: self.screen.position(heading), f"{heading} sidebar entry")
        self.write(f"\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m".encode())
        self.view(title or heading, article, count)

    def live_config(self):
        return tomllib.loads(self.raw("config", "show", "--effective").stdout)["general"]

    def apply_reload(self):
        before = self.call("doctor")["configuration_generation"]
        atomic_text(self.config, self.config_text.replace("offline = false", "offline = true"))
        self.wait(lambda: self.call("doctor")["configuration_generation"] > before and self.live_config()["offline"],
                  "offline candidate commit")
        blocked = self.raw("update", "--all")
        if blocked.returncode != 5:
            raise RuntimeError(f"offline request expected code 5, got {blocked.returncode}")
        offline = self.call("doctor")["configuration_generation"]
        atomic_text(self.config, self.config_text.replace('interval = "manual"', 'interval = "1ns"'))
        self.wait(lambda: self.call("doctor").get("configuration_error"), "invalid candidate rejected")
        if self.call("doctor")["configuration_generation"] != offline or not self.live_config()["offline"]:
            raise RuntimeError("invalid candidate superseded the active offline settings")
        atomic_text(self.config, self.config_text)
        self.wait(lambda: self.call("doctor")["configuration_generation"] > offline and not self.live_config()["offline"],
                  "valid candidate restores online mode")

    def browser_views(self, observed):
        self.select(ALPHA_TITLE, "ALPHA", observed)
        self.select(BETA_TITLE, "BETA", 1)
        self.select(SAVED_ALPHA, "ALPHA", observed)
        self.select(SAVED_BETA, "BETA", 1)
        self.write(b"2\x06")
        self.write(b"cancel-marker")
        self.wait(lambda: any("cancel-marker" in row[33:] and "0/0" in row
                              for row in self.screen.snapshot().splitlines()),
                  "the incremental search actually produced its empty preview")
        self.write(b"\x1b")
        self.view(SAVED_BETA, "BETA", 1)
        self.wait(lambda: "cancel-marker" not in self.screen.snapshot(), "search cancellation restored prior view")
        self.write(b"\x06title:ALPHA\r")
        self.view("All", "ALPHA", observed)
        self.select(ALPHA_TITLE, "ALPHA", observed)
        self.write(b"2R")
        self.view(ALPHA_TITLE, "ALPHA", observed)

    def mutations(self, observed):
        entries = self.call("search", "title:ALPHA OR title:BETA", "--limit", "2")
        ids = [str(row["id"]) for row in entries]
        if len(set(ids)) != 2:
            raise RuntimeError("expected two different synthetic IDs for batch")
        if self.call("article", "batch", "read", *ids)["changed"] != 2:
            raise RuntimeError("per-file CLI batch did not mark two articles")
        if self.call("unread")["unread"] != observed - 1:
            raise RuntimeError("read batch is not reflected in IPC")
        if self.call("article", "undo")["changed"] != 2 or self.call("unread")["unread"] != observed + 1:
            raise RuntimeError("batch Undo did not restore all unread states")
        accepted = self.call("job", "start", "search", "title:ALPHA", "--count")
        job = str(accepted["job_id"])
        self.wait(lambda: self.call("job", "status", job)["state"] == "succeeded", "async query finished")
        if self.call("job", "result", job)["count"] != observed:
            raise RuntimeError("async search count differs from independent synthetic article count")

    def backup(self):
        # A completed backup is actually restored and checked, not just found.
        # Every generated archive and restore root is deleted by TemporaryDirectory.
        with tempfile.TemporaryDirectory(prefix="backup-check-", dir=self.root) as folder:
            scratch = pathlib.Path(folder)
            archive = scratch / "temporary.perch-backup"
            self.call("backup", "create", str(archive))
            other = ("--config-dir", str(scratch / "config"), "--data-dir", str(scratch / "data"))
            stat = self.raw(*other, "backup", "restore", str(archive), "--yes")
            if stat.returncode or self.call(*other, "database", "check")["integrity"] != "ok":
                raise RuntimeError(f"separate restored database failed integrity: {stat.stderr[:200]}")

    def run(self, index, observed):
        self.browser_views(observed)
        self.mutations(observed)
        if self.call("search", 'body:"dummy authenticated body must not persist"', "--count")["count"] != 0:
            raise RuntimeError("authenticated fixture body was searchable with retention disabled")
        if index % RELOAD_EVERY == 0:
            self.apply_reload()
        if index % BACKUP_EVERY == 0:
            self.backup()
        return list(cycle_checks(index))

    def persisted_state(self) -> bool:
        try:
            path = self.data / "state" / "view-v1.json"
            value = json.loads(path.read_text(encoding="utf-8"))
            return value["version"] == 1 and "query" not in value and "search" not in value
        except (OSError, ValueError, KeyError, TypeError):
            return False
