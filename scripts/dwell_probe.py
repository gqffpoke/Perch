"""Run the ignored native dwell benchmark on a fresh marked clone only.

python scripts/dwell_probe.py --source <synthetic 300000 or 1000000 directory> \
    --scratch <existing local scratch directory> --binary <extracted perch> \
    --harness <compiled tui_ipc_flow integration test executable>

The clone, migration backup and extra write counter live only for this run.
Timing includes delivery over a real terminal and a small test-only SQL trigger.
Use --start-when <new marker path> to stage several profiles before measuring
one at a time. Only create that marker when no builds/other tests are running.
"""
import argparse
from contextlib import closing
import hashlib
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import time


def require(condition: bool, detail: str) -> None:
    if not condition:
        raise RuntimeError(detail)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def benchmark(source: Path, scratch: Path, binary: Path, harness: Path,
              start_when: Path | None) -> None:
    seed = source / "perch.db"
    wal = source / "perch.db-wal"
    require((source / "PERCH-SYNTHETIC").is_file() and seed.is_file()
            and not seed.is_symlink(), "use only a generated benchmark profile")
    require(not wal.exists() or not wal.stat().st_size, "use a quiescent seed with empty WAL")
    require(not scratch.is_relative_to(source), "keep temporary files outside the source")
    require(shutil.disk_usage(scratch).free > seed.stat().st_size * 2 + 1024**3,
            "need disk space for a clone, a migration backup and the safety margin")
    require(binary.is_file() and harness.is_file(), "expected a packaged binary and a native test")
    if start_when:
        require(start_when.parent.is_dir() and not start_when.exists(), "need a fresh start marker")
    expected = digest(binary)
    print("binary_sha256", expected, "seed_bytes", seed.stat().st_size, flush=True)

    with tempfile.TemporaryDirectory(prefix="phase6-dwell-", dir=scratch) as directory:
        clone = Path(directory)
        database = clone / "perch.db"
        shutil.copyfile(seed, database)
        config = clone / "config"
        config.mkdir()
        (config / "config.toml").write_text(
            "[general]\noffline=true\nremember_ui=false\n[storage]\nretention='unlimited'\n",
            encoding="utf-8",
        )
        with closing(sqlite3.connect(database)) as db:
            old = db.execute("PRAGMA user_version").fetchone()[0]
            size = db.execute("SELECT count(*) FROM articles").fetchone()[0]
        require(old in (4, 5) and size in (300_000, 1_000_000), "not the expected synthetic dataset")
        # A single offline write opens the normal writer (including its v4
        # migration path), without changing the articles or opening the network.
        env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR", "LANG") if k in os.environ}
        env.update({k: str(clone) for k in ("HOME", "USERPROFILE", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR")})
        env["PERCH_PROFILE"] = "default"
        started = time.monotonic()
        subprocess.run(
            [binary, "--config-dir", config, "--data-dir", clone, "--non-interactive",
             "feed", "add", "https://dwell.invalid/not-fetched", "--offline"],
            env=env, cwd=clone, stdin=subprocess.DEVNULL, check=True, timeout=900,
        )
        print(f"{size} articles: offline write including v{old} -> v5 open "
              f"{time.monotonic() - started:.3f}s", flush=True)

        with closing(sqlite3.connect(database)) as db:
            require(db.execute("PRAGMA user_version").fetchone()[0] == 5, "v5 migration missing")
            if old == 4:
                require(len(list(clone.glob("perch.db.before-migration-*.db"))) == 1,
                        "v4 migration did not keep a safety copy")
            # Independent oracle for the first 22 ranks in this inbox. The
            # opening cursor (rank 1) must never be marked during the test.
            ids = [row[0] for row in db.execute("""
                SELECT a.id FROM articles a INDEXED BY timeline
                CROSS JOIN article_states s ON a.id=s.article_id
                WHERE s.read_at IS NULL AND s.hidden=0
                ORDER BY a.fetched DESC, a.id DESC LIMIT 22
            """)]
            require(len(ids) == 22, "synthetic seed has too few unread rows")
            undo = db.execute("SELECT count(*), max(id) FROM operations").fetchone()
            # Count all read_at writes, even self-assignments. Do not interpret
            # the number of affected rows as the number of SQLite page writes.
            db.executescript("""
                CREATE TABLE dwell_writes(id INTEGER, before_read INTEGER, after_read INTEGER,
                                          before_pin INTEGER, after_pin INTEGER);
                CREATE TRIGGER count_dwell AFTER UPDATE OF read_at ON article_states
                BEGIN
                    INSERT INTO dwell_writes VALUES(NEW.article_id, OLD.read_at, NEW.read_at,
                                                    OLD.manual_read, NEW.manual_read);
                END;
            """)
        (clone / "PERCH-DWELL-CLONE").write_text("Generated disposable clone\n", encoding="utf-8")
        env.update(PERCH_DWELL_DATA=str(clone), PERCH_TUI_RELEASE=str(binary))
        if start_when:
            print(f"{size} ready, waiting for {start_when}", flush=True)
            deadline = time.monotonic() + 30 * 60
            while not start_when.is_file():
                require(time.monotonic() < deadline, "timed out waiting for start marker")
                time.sleep(0.5)
        require(digest(binary) == expected, "binary changed after migration")
        subprocess.run(
            [harness, "dwell::release_dwell_large", "--ignored", "--exact", "--nocapture"],
            cwd=clone, env=env, stdin=subprocess.DEVNULL, check=True, timeout=120,
        )
        require(digest(binary) == expected, "binary changed during measurement")
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
            writes = db.execute("SELECT * FROM dwell_writes ORDER BY rowid").fetchall()
            require([w[0] for w in writes] == ids[1:], f"wrong article or repeated write: {writes}")
            require(all(w[1] is None and w[2] is not None and w[3] == w[4] for w in writes),
                    f"not a pure unread -> read transition: {writes}")
            require(db.execute("SELECT count(*), max(id) FROM operations").fetchone() == undo,
                    "dwell polluted Undo history")
        print(f"{size} verified: {len(writes)} read_at row writes, ranks 2..22 once each; "
              "no manual override, no extra writes, no Undo append.", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("source", "scratch", "binary", "harness"):
        parser.add_argument(f"--{flag}", type=Path, required=True)
    parser.add_argument("--start-when", type=Path, help="wait up to 30 minutes for a new marker file")
    args = parser.parse_args()
    benchmark(args.source.resolve(strict=True), args.scratch.resolve(strict=True),
              args.binary.resolve(strict=True), args.harness.resolve(strict=True),
              args.start_when.absolute() if args.start_when else None)


if __name__ == "__main__":
    main()
