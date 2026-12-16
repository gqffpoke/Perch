"""Build the isolated metadata-only subscription benchmark corpus.

Requires a generated, quiescent v4 or v5 million-row profile with PERCH-SYNTHETIC.
Only a new scratch output directory is modified; never use a real profile.
Usage: python scripts/browse_fixture.py <source directory> <new output directory>
       python scripts/browse_fixture.py --active-refresh <curated source> <new output>
       python scripts/browse_fixture.py --lifecycle <synthetic source> <new output>
"""

import argparse
from pathlib import Path
import shutil
import sqlite3


SIZES = ((0, None), (20, 40_001), (200, 60_001), (2000, 100_001), (20000, 100_001))
BASE = """
CREATE TEMP TABLE bench_sizes(n INTEGER PRIMARY KEY,batch_start INTEGER);
CREATE TEMP TABLE bench_base(article_id INTEGER PRIMARY KEY, delivery INTEGER);
INSERT INTO bench_base
    SELECT a.id,a.representative FROM articles a
    JOIN article_states s ON s.article_id=a.id AND s.read_at IS NULL AND NOT s.hidden
    WHERE a.id BETWEEN 40001 AND 300000;
"""
DELIVERIES = """
WITH ranked AS (
    SELECT z.n,f.id AS new_feed,b.delivery,
           row_number() OVER(PARTITION BY z.n ORDER BY b.article_id) AS ord
    FROM bench_sizes z
    JOIN feeds f ON f.title=printf('BenchFeed-%05d',z.n)
    JOIN bench_base b ON b.article_id>=z.batch_start
)
INSERT INTO feed_entries(
    article_id,feed_id,identity,external_id,title,url,canonical_url,author,
    published,content_hash,quality,isolated
)
SELECT e.article_id,r.new_feed,e.identity,e.external_id,e.title,e.url,e.canonical_url,
       e.author,e.published,e.content_hash,e.quality,e.isolated
FROM ranked r JOIN feed_entries e ON e.id=r.delivery WHERE r.ord<=r.n;
"""


def build(source: Path, destination: Path) -> list[tuple[str, int]]:
    source = source.resolve(strict=True)
    db = source / "perch.db"
    wal = source / "perch.db-wal"
    if not (source / "PERCH-SYNTHETIC").is_file() or not db.is_file():
        raise ValueError("Only a marked generated database may be used")
    if wal.exists() and wal.stat().st_size:
        raise ValueError("Source WAL is not empty; use a quiescent benchmark image")
    destination = destination.absolute()
    if not destination.name.startswith("phase4-curated-browse-"):
        raise ValueError("Use a new phase4-curated-browse-* output directory")
    destination.mkdir(parents=False, exist_ok=False)
    clone = destination / "perch.db"
    shutil.copyfile(db, clone)
    with sqlite3.connect(clone) as conn:
        conn.execute("PRAGMA foreign_keys=ON")
        version = conn.execute("PRAGMA user_version").fetchone()[0]
        articles = conn.execute("SELECT count(*) FROM articles").fetchone()[0]
        if version not in (4, 5) or articles != 1_000_000:
            raise ValueError("Expected schema v4/v5 and exactly one million synthetic articles")
        conn.executescript("BEGIN IMMEDIATE;\n" + BASE)
        parent = conn.execute(
            "INSERT INTO folders(name,norm) VALUES('Bench Folder','bench folder')"
        ).lastrowid
        for count, start in SIZES:
            conn.execute(
                """INSERT INTO feeds(
                       url,title,folder_id,paused,archived,pinned,next_fetch,failures,settings,tags
                   ) VALUES(?,?,?,1,0,1,0,0,'{}','[]')""",
                (f"https://phase4.invalid/{count}", f"BenchFeed-{count:05d}", parent),
            )
            if start is not None:
                conn.execute("INSERT INTO bench_sizes VALUES(?,?)", (count, start))
        conn.execute(DELIVERIES)
        results = conn.execute(
            """SELECT f.title,count(e.id) FROM feeds f
               LEFT JOIN feed_entries e ON e.feed_id=f.id
               WHERE f.folder_id=? GROUP BY f.id ORDER BY f.title""",
            (parent,),
        ).fetchall()
        expected = [(f"BenchFeed-{count:05d}", count) for count, _ in SIZES]
        if results != expected:
            raise ValueError(f"Unexpected fixture sizes: {results}")
        bad = conn.execute("PRAGMA foreign_key_check").fetchone()
        if bad is not None:
            raise ValueError(f"Invalid copied fixture: {bad}")
        conn.commit()
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    (destination / "PERCH-SYNTHETIC").write_text(
        "Metadata-only curated Perch benchmark. Use the runtime benchmark read-only.\n",
        encoding="utf-8",
    )
    return results


def clone_for_native_test(source: Path, destination: Path, lifecycle: bool) -> None:
    source = source.resolve(strict=True)
    db = source / "perch.db"
    wal = source / "perch.db-wal"
    if not (source / "PERCH-SYNTHETIC").is_file() or not db.is_file():
        raise ValueError("Only a marked, read-only synthetic corpus may be copied")
    if wal.exists() and wal.stat().st_size:
        raise ValueError("Source WAL is not empty; use a quiescent benchmark image")
    destination = destination.absolute()
    prefix, marker = (
        ("phase5-browse-", "PERCH-PHASE5-BROWSE")
        if lifecycle
        else ("phase4-active-refresh-", "PERCH-ACTIVE-REFRESH-BENCH")
    )
    if not destination.name.startswith(prefix):
        raise ValueError(f"Use a new {prefix}* output directory")
    destination.mkdir(parents=False, exist_ok=False)
    shutil.copyfile(db, destination / "perch.db")
    (destination / marker).write_text(
        "Disposable clone for a native benchmark; never use a normal profile.\n",
        encoding="utf-8",
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--active-refresh", action="store_true")
    modes.add_argument("--lifecycle", action="store_true")
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    if args.active_refresh or args.lifecycle:
        clone_for_native_test(args.source, args.destination, args.lifecycle)
    else:
        for title, size in build(args.source, args.destination):
            print(f"{title}: {size} unread deliveries")


if __name__ == "__main__":
    main()
