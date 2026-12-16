//! Run against a marked synthetic v4 fixture only, using a read-only connection.
//! phase4 DATABASE SAMPLES quick|matrix
use perch_storage::{SearchOptions, SnapshotTiming, Store};
use rusqlite::{Connection, OpenFlags, params_from_iter, types::Value};
use std::{
    error::Error,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

type Bench<T> = Result<T, Box<dyn Error>>;
const FIRST: usize = 50;

fn check_fixture(path: &Path) -> Bench<()> {
    if path
        .parent()
        .is_some_and(|p| p.join("PERCH-SYNTHETIC").is_file())
        && path.is_file()
    {
        Ok(())
    } else {
        Err("Expected a marked synthetic fixture".into())
    }
}

fn oracle(db: &Connection, n: i64, label: &str, opts: &SearchOptions) -> Bench<Vec<i64>> {
    if label == "empty" || label == "empty-feed" {
        return Ok(vec![]);
    }
    if opts.feed_id.is_some() || opts.folder.is_some() || label == "folder-query" {
        let scope = if opts.feed_id.is_some() {
            "e.feed_id=?"
        } else {
            "p.path=?"
        };
        let value = opts.feed_id.map(Value::Integer).unwrap_or_else(|| {
            opts.folder
                .clone()
                .unwrap_or_else(|| "news/0".into())
                .into()
        });
        let unread = if opts.unread {
            "AND s.read_at IS NULL"
        } else {
            ""
        };
        let mut stmt = db.prepare(&format!(
            "SELECT a.id FROM articles a JOIN feed_entries e ON e.article_id=a.id
             JOIN feeds f ON f.id=e.feed_id LEFT JOIN folder_paths p ON p.id=f.folder_id
             JOIN article_states s ON s.article_id=a.id
             WHERE f.archived=0 AND {scope} {unread} GROUP BY a.id ORDER BY a.fetched DESC,a.id DESC"
        ))?;
        return Ok(stmt
            .query_map(params_from_iter([value]), |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?);
    }
    let ids = (0..n)
        .rev()
        .filter(|i| match label {
            "unread" => (i + 1) % 10 == 0,
            "jp1" | "saved" | "or" => i % 357 == 0,
            "jp2" => i % 797 == 0,
            "regex" => i % 357 != 0 && i % 10 == 1,
            "high" => i % 357 != 0,
            _ => true,
        })
        .map(|i| i + 1)
        .collect();
    Ok(ids)
}

fn statistics(times: impl Iterator<Item = Duration>) -> String {
    let mut ns: Vec<_> = times.map(|d| d.as_secs_f64() * 1e3).collect();
    ns.sort_by(f64::total_cmp);
    let first = ns[(ns.len() - 1) / 2];
    let p95 = ns[(ns.len() * 95).div_ceil(100) - 1];
    let max = ns[ns.len() - 1];
    format!("{first:.3}/{p95:.3}/{max:.3}")
}

fn run(path: &Path, reps: usize, matrix: bool, only: Option<&str>, prefix_only: bool) -> Bench<()> {
    check_fixture(path)?;
    let db = Store::reader(path)?;
    let raw = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let n = db.stats()?.articles;
    let mut mode = vec![
        ("all", SearchOptions::default()),
        (
            "unread",
            SearchOptions {
                unread: true,
                ..Default::default()
            },
        ),
        (
            "empty-feed",
            SearchOptions {
                feed_id: Some(i64::MAX),
                ..Default::default()
            },
        ),
        (
            "feed",
            SearchOptions {
                feed_id: Some(1),
                ..Default::default()
            },
        ),
        (
            "feed-unread",
            SearchOptions {
                feed_id: Some(if n == 1_000_000 { 1000 } else { 300 }),
                unread: true,
                ..Default::default()
            },
        ),
        (
            "folder",
            SearchOptions {
                folder: Some("news/0".into()),
                ..Default::default()
            },
        ),
        (
            "folder-query",
            SearchOptions {
                search: "folder:\"NEWS/0\"".into(),
                ..Default::default()
            },
        ),
        (
            "saved",
            SearchOptions {
                search: "search:needle".into(),
                saved: [("needle".into(), "title:惑星".into())].into(),
                ..Default::default()
            },
        ),
    ];
    if matrix {
        for (name, expression) in [
            ("all-query", "is:read OR is:unread"),
            ("empty", "title:不存在zzzzqqq"),
            ("jp1", "title:惑"),
            ("jp2", "body:銀河"),
            ("regex", "title:/^Daily .*1$/"),
            ("not", "NOT title:存在しない語Zq"),
            ("or", "title:惑星 OR title:存在しない語Zq"),
            ("high", "title:daily"),
        ] {
            mode.push((
                name,
                SearchOptions {
                    search: expression.into(),
                    ..Default::default()
                },
            ));
        }
    }
    println!("fixture logical stories={n}; warm repetitions={reps}; prefix={FIRST}");
    for (name, opts) in mode {
        if only.is_some_and(|only| only != name) {
            continue;
        }
        let expected = oracle(&raw, n, name, &opts)?;
        if prefix_only {
            let mut delay = Vec::new();
            let mut cleanup = Vec::new();
            for i in 0..=reps {
                let requested = Instant::now();
                let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let mut sent = None;
                let cancelled = db.snapshot_progressive(&opts, stop.clone(), FIRST, |rows| {
                    assert!(
                        rows.iter()
                            .map(|r| r.article.id)
                            .eq(expected.iter().take(FIRST).copied())
                    );
                    sent = Some(Instant::now());
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    Ok(())
                });
                assert!(matches!(cancelled, Err(perch_storage::Error::Cancelled)));
                let sent = sent.ok_or("Missing prefix")?;
                if i > 0 {
                    delay.push(sent.duration_since(requested));
                    cleanup.push(sent.elapsed());
                }
            }
            println!(
                "{name} count={} prefix_ms={} cleanup_after_cancel_ms={}",
                expected.len(),
                statistics(delay.into_iter()),
                statistics(cleanup.into_iter())
            );
            continue;
        }
        let mut times = Vec::<SnapshotTiming>::new();
        for iteration in 0..=reps {
            let cancel = Arc::default();
            let (list, timing) =
                db.snapshot_progressive_profiled(&opts, cancel, FIRST, |prefix| {
                    if !prefix
                        .iter()
                        .map(|p| p.article.id)
                        .eq(expected.iter().take(FIRST).copied())
                    {
                        return Err(perch_storage::Error::Invalid(
                            "First visible IDs differ from oracle",
                        ));
                    }
                    if prefix
                        .iter()
                        .enumerate()
                        .any(|(i, p)| p.index != i || p.removed || !p.article.entry.body.is_empty())
                    {
                        return Err(perch_storage::Error::Invalid(
                            "Invalid provisional ordinal or metadata",
                        ));
                    }
                    Ok(())
                })?;
            assert_eq!(list.total(), expected.len(), "{name}");
            if iteration == 0 {
                let mut position = 0;
                list.visit_ids(0..list.total(), &Default::default(), |i, id| {
                    if i != position || expected.get(position) != Some(&id) {
                        return Err(perch_storage::Error::Invalid(
                            "Frozen result differs from independent ID oracle",
                        ));
                    }
                    position += 1;
                    Ok(())
                })?;
                assert_eq!(position, expected.len(), "{name}");
            } else {
                times.push(timing);
            }
        }
        println!(
            "{name} count={} prefix_ms={} prepare_ms={} first_match_ms={} hydrate_ms={} scan_ms={} scratch_ms={} total_ms={}",
            expected.len(),
            statistics(times.iter().filter_map(|t| t.prefix_ready)),
            statistics(times.iter().map(|t| t.prepare)),
            if expected.is_empty() {
                "-".into()
            } else {
                statistics(times.iter().filter_map(|t| t.first_match))
            },
            statistics(times.iter().map(|t| t.hydrate_prefix)),
            statistics(times.iter().map(|t| t.scan)),
            statistics(times.iter().map(|t| t.scratch_write)),
            statistics(times.iter().map(|t| t.total)),
        );
    }
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = flag.clone();
    let started = Instant::now();
    let stopped = db.snapshot_progressive(&SearchOptions::default(), flag, FIRST, |_| {
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    });
    assert!(matches!(stopped, Err(perch_storage::Error::Cancelled)));
    println!(
        "cancel-at-prefix clean-return-after-total-ms {:.3}",
        started.elapsed().as_secs_f64() * 1e3
    );
    Ok(())
}

fn main() -> Bench<()> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("Expected a marked fixture path")?;
    let reps: usize = args
        .next()
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("20")
        .parse()?;
    if !(1..=100).contains(&reps) {
        return Err("Expected 1..100 repetitions".into());
    }
    let mode = args.next();
    let only = args.next();
    let prefix_only = mode.as_deref().is_some_and(|v| v == "prefix");
    run(
        Path::new(&path),
        reps,
        prefix_only || mode.as_deref().is_some_and(|v| v == "matrix"),
        only.as_deref().and_then(std::ffi::OsStr::to_str),
        prefix_only,
    )
}
