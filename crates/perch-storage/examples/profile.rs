//! Isolated, deterministic, file-backed benchmark. Never opens an existing profile.
//! Run: cargo run --release -p perch-storage --example profile -- 1000000
use perch_core::{Action, Document, Manual, Rule, RuleSet, Trigger};
use perch_storage::{Attachment, Change, Entry, Feed, SearchOptions, Store};
use rusqlite::{Connection, OpenFlags};
use std::{
    error::Error,
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tempfile::Builder;

type BenchResult<T> = Result<T, Box<dyn Error>>;
const BATCH: usize = 100;
const EPOCH: i64 = 1_795_000_000_000;
const STEPS: [(usize, usize); 4] = [
    (1_000, 10),
    (50_000, 100),
    (300_000, 300),
    (1_000_000, 1_000),
];

fn seed(id: usize) -> u64 {
    let mut x = (id as u64) ^ 0x5065726368;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}
fn fixture(i: usize) -> Entry {
    let n = seed(i);
    let unit = match n % 10 {
        0..=4 => "東京 大阪 日本語と技術のニュース、山と川と海を散歩する。 ",
        5..=8 => "A small bird follows news about databases and software engineering. ",
        _ => "Music 🎵 春と夏 Perch writes about books and RSS. ",
    };
    let bytes = match (n / 10) % 100 {
        0..=29 => 640,
        30..=69 => 2800,
        70..=94 => 8100,
        95..=98 => 24000,
        _ => 103000,
    };
    let mut body = unit.repeat(bytes / unit.len());
    if i.is_multiple_of(797) {
        body.push_str("銀河宇宙 Ｃ＃ .ＮＥＴ ① e\u{301} \"&\" ﾊﾟ");
    }
    if (n / 1000) % 10 < 7 {
        body = format!("<p>{body}</p>");
    }
    let title = if i.is_multiple_of(357) {
        format!("技術短報：惑星軌道 {i}")
    } else {
        format!("Daily {i}")
    };
    let attachments = if (n / 10000).is_multiple_of(10) {
        vec![Attachment {
            url: format!("https://bench.invalid/img/{i}"),
            mime: "image/png".into(),
            size: Some(1024),
        }]
    } else {
        vec![]
    };
    Entry {
        title,
        external_id: Some(format!("entry-{i}")),
        url: format!("https://bench.invalid/item/{i}"),
        body,
        summary: "Local deterministic fixture".into(),
        published: Some(EPOCH + i as i64),
        attachments,
        ..Default::default()
    }
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn sample<F: FnMut() -> BenchResult<()>>(label: &str, mut f: F) -> BenchResult<()> {
    f()?;
    let mut times = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        f()?;
        times.push(ms(t));
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{label}: {:.3}/{:.3}/{:.3} ms",
        times[9], times[18], times[19]
    );
    Ok(())
}

fn configure(db: &Store, all: &[i64]) -> BenchResult<()> {
    let read: Vec<_> = all.iter().copied().filter(|id| id % 10 != 0).collect();
    db.change(&read, &Change::Read(true), EPOCH + 100_000_000)?;
    for (offset, change) in [(1, Change::Star(true)), (2, Change::Later(true))] {
        let flags: Vec<_> = all.iter().copied().filter(|id| id % 50 == offset).collect();
        db.change(&flags, &change, EPOCH)?;
    }
    Ok(())
}
fn run(db: &Store, path: &std::path::Path, n: usize) -> BenchResult<()> {
    let all: Vec<i64> = (1..=n as i64).collect();
    for size in [100, 1000, 10000, 100000, 1000000]
        .into_iter()
        .filter(|&v| v <= n)
    {
        let now = Instant::now();
        let done = db.change(&all[..size], &Change::Read(true), EPOCH + 99_000_000)?;
        let a = ms(now);
        let now = Instant::now();
        assert_eq!(db.undo()?, done);
        println!(
            "bulk {size} delta={done}: apply={a:.1} undo={:.1} ms",
            ms(now)
        );
    }
    configure(db, &all)?;
    query_bench(db, path, n)
}

fn series(times: &mut [f64]) -> String {
    times.sort_by(f64::total_cmp);
    format!(
        "{:.3}/{:.3}/{:.3}",
        times[times.len() / 2 - 1],
        times[(times.len() * 95).div_ceil(100) - 1],
        times[times.len() - 1]
    )
}

fn bulk(db: &Store, n: usize, reps: usize) -> BenchResult<()> {
    let all: Vec<_> = (1..=n as i64).collect();
    for dense in [true, false] {
        // Explicitly mark all rows read first (dense), or only nine out of ten
        // as read (sparse). Since every change pins manual state, mark the
        // remainder unread explicitly as well. Opposite read direction
        // gives exact delta 100% (dense) or 10% (sparse).
        db.change(&all, &Change::Read(true), EPOCH)?;
        if !dense {
            let thin: Vec<_> = all.iter().copied().filter(|id| id % 10 == 0).collect();
            db.change(&thin, &Change::Read(false), EPOCH)?;
        }
        for size in [100, 1000, 10000, 100000, 1000000]
            .into_iter()
            .filter(|&v| v <= n)
        {
            let change = Change::Read(!dense);
            let sample = &all[..size];
            let want = if dense { size } else { size / 10 };
            let mut p = Vec::with_capacity(reps);
            let mut a = Vec::with_capacity(reps);
            let mut u = Vec::with_capacity(reps);
            for iter in 0..=reps {
                let t = Instant::now();
                let plan = db.plan_change(sample, &change, EPOCH)?;
                let pre = ms(t);
                assert_eq!((plan.selected, plan.changed), (size, want));
                let t = Instant::now();
                let applied = db.change(sample, &change, EPOCH)?;
                let applied_ms = ms(t);
                assert_eq!(applied, want);
                let t = Instant::now();
                assert_eq!(db.undo()?, want);
                let undone = ms(t);
                if iter > 0 {
                    p.push(pre);
                    a.push(applied_ms);
                    u.push(undone);
                }
            }
            println!(
                "bulk dense={dense} selected={size} changed={want} preflight ms={} apply ms={} undo ms={}",
                series(&mut p),
                series(&mut a),
                series(&mut u)
            );
            std::io::stdout().flush()?;
        }
    }
    db.check()?;
    Ok(())
}

fn rules_sample() -> BenchResult<()> {
    let variants = [
        "家庭菜園と料理の写真を季節ごとに整理した。夏は茄子と朝顔。",
        "Thunderstorms cleared just before the morning flight near Seattle.",
        "移動平均フィルタによる測定データの平滑化。変換行列と量子化の影響。",
        "Neolithic pottery fragments were documented beside the ancient spring.",
        "地域の温泉巡り：硫黄泉、炭酸水、遊歩道と雪解けの渓谷。",
        "Graph indexing for millions of posts benefits from bounded memory.",
        "雪祭りの照明の反射が雪像を柔らかく彩り、角度ごとに見え方が変わる。",
        "Seed exchange, pollinator habitats, and biodiversity in coastal meadows.",
        "クラシック音楽の演奏会で低弦の小さな動きを聴き分けた。",
        "Repainting the old bicycle revealed a factory badge beneath faded enamel.",
    ];
    let vocab = [
        "オパール",
        "雨粒",
        "座標",
        "稜線",
        "温度",
        "舞台",
        "雀",
        "森林",
        "星座",
        "洋書",
        "migration",
        "weights",
        "blueberry",
        "roots",
        "pane",
        "keyboard",
        "frontier",
        "chairs",
        "notebook",
        "glare",
        "魔術",
        "文鎮",
        "南方",
        "灯台",
        "極小",
        "孤島",
        "積乱雲",
        "汽水",
        "七夕",
        "密林",
        "granite",
        "octopus",
        "larynx",
        "recorder",
        "legend",
        "sundial",
        "optics",
        "collation",
        "vowels",
        "spigot",
        "旅客船",
        "設計図",
        "構文",
        "時計",
        "調弦",
        "遮音",
        "年輪",
        "四月",
        "トマト",
        "枕木",
    ];
    let rules: Vec<_> = vocab
        .iter()
        .enumerate()
        .map(|(i, word)| Rule {
            id: format!("r{i}"),
            name: (*word).into(),
            enabled: true,
            condition: format!("body:{word}"),
            on: vec![Trigger::NewArticle],
            actions: vec![Action::AddScore { value: 1 }],
        })
        .collect();
    let rules = RuleSet::compile(&rules)?;
    let docs: Vec<_> = (0..100)
        .map(|i| Document {
            title: format!("Mixed profile {i}"),
            body: format!(
                "{} {} {} {}",
                variants[i % 10],
                vocab[i % 50],
                vocab[(i + 11) % 50],
                vocab[(i + 21) % 50]
            ),
            ..Default::default()
        })
        .collect();
    sample("50-rules over 100 varied docs", || {
        for doc in &docs {
            let fx = rules.evaluate(
                std::slice::from_ref(doc),
                &Manual::default(),
                Trigger::NewArticle,
                EPOCH,
            )?;
            assert!(fx.score >= 3);
        }
        Ok(())
    })
}
fn tags_sample(db: &Store, path: &std::path::Path, n: usize) -> BenchResult<()> {
    // Fixture seeding only. No app code relies on direct writes.
    let raw = Connection::open(path)?;
    raw.execute(
        "INSERT OR IGNORE INTO article_tags(article_id,name,manual)
        SELECT id,'frequent',1 FROM articles WHERE id%4=0",
        [],
    )?;
    drop(raw);
    let saved: std::collections::HashMap<_, _> = (0..20)
        .map(|i| {
            let expr = match i % 4 {
                0 => "tag:frequent",
                1 => "title:惑星",
                2 => "body:銀河",
                _ => "title:惑星 body:銀河",
            };
            (format!("saved-{i}"), expr.into())
        })
        .collect();
    let expected: Vec<_> = (1..=n as i64)
        .rev()
        .filter(|id| id % 4 == 0)
        .take(50)
        .collect();
    sample("frequent existing tag", || {
        let got = db.list(&SearchOptions {
            search: "tag:frequent".into(),
            limit: Some(50),
            ..Default::default()
        })?;
        assert!(got.iter().map(|a| a.id).eq(expected.iter().copied()));
        Ok(())
    })?;
    for (index, query) in saved.keys().enumerate() {
        let ids = db.list(&SearchOptions {
            search: format!("search:{query}"),
            saved: saved.clone(),
            limit: Some(50),
            ..Default::default()
        })?;
        assert!(!ids.is_empty(), "{index}: {query}");
    }
    sample("run 20 saved searches", || {
        for id in saved.keys() {
            let opts = SearchOptions {
                search: format!("search:{id}"),
                saved: saved.clone(),
                limit: Some(50),
                ..Default::default()
            };
            assert!(!db.list(&opts)?.is_empty());
        }
        Ok(())
    })?;
    sample("frequent body phrase", || {
        assert_eq!(
            db.list(&SearchOptions {
                search: "body:東京".into(),
                limit: Some(50),
                ..Default::default()
            })?
            .len(),
            50
        );
        Ok(())
    })
}

fn query_bench(db: &Store, path: &std::path::Path, n: usize) -> BenchResult<()> {
    let stats = db.stats()?;
    let raw = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let sqlite: String = raw.query_row("SELECT sqlite_version()", [], |r| r.get(0))?;
    println!("sqlite={sqlite} stats={stats:?}");
    assert_eq!(stats.articles as usize, n);
    assert_eq!(stats.unread as usize, n / 10);
    if let Ok(mut q)=raw.prepare("SELECT CASE WHEN name LIKE 'article_search%' THEN 'tri' WHEN name LIKE 'short_search%' THEN 'short' ELSE 'other' END kind,sum(pgsize) FROM dbstat GROUP BY kind"){
        for row in q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?)))?{println!("bytes: {:?}",row?);}
    }
    sample("open", || {
        drop(Store::reader(path)?);
        Ok(())
    })?;
    sample("unread-first", || {
        let q = SearchOptions {
            unread: true,
            limit: Some(50),
            ..Default::default()
        };
        assert_eq!(db.list(&q)?.len(), 50);
        Ok(())
    })?;
    sample("unread-count", || {
        assert_eq!(db.unread()?, (n / 10) as i64);
        Ok(())
    })?;
    for (label, options) in [
        (
            "feed",
            SearchOptions {
                feed_id: Some(1),
                ..Default::default()
            },
        ),
        (
            "starred",
            SearchOptions {
                search: "is:starred".into(),
                ..Default::default()
            },
        ),
        (
            "published",
            SearchOptions {
                sort: "published".into(),
                ..Default::default()
            },
        ),
        (
            "title-sort",
            SearchOptions {
                sort: "title".into(),
                ..Default::default()
            },
        ),
        (
            "feed-sort",
            SearchOptions {
                sort: "feed".into(),
                ..Default::default()
            },
        ),
        (
            "score",
            SearchOptions {
                sort: "score".into(),
                ..Default::default()
            },
        ),
        (
            "updated",
            SearchOptions {
                sort: "updated".into(),
                ..Default::default()
            },
        ),
        (
            "missing-tag",
            SearchOptions {
                search: "tag:unassigned".into(),
                ..Default::default()
            },
        ),
    ] {
        sample(label, || {
            let hits = db.list(&SearchOptions {
                limit: Some(50),
                ..options.clone()
            })?;
            assert_eq!(hits.len(), if label == "missing-tag" { 0 } else { 50 });
            Ok(())
        })?;
    }
    sample("sidebar", || {
        assert_eq!(db.unread_counts()?.total, n as i64 / 10);
        Ok(())
    })?;
    std::io::stdout().flush()?;
    // Oracle uses integer divisibility from the generator, not production query evaluation.
    for (term, period) in [
        ("title:惑", 357),
        ("title:惑星", 357),
        ("title:惑星軌道", 357),
        ("body:銀", 797),
        ("body:銀河", 797),
        ("body:銀河宇宙", 797),
        ("body:C#", 797),
        ("body:.net", 797),
        ("body:パ", 797),
        ("body:é", 797),
        ("body:①", 797),
        ("body:絶無", 0),
        ("body:絶無零", 0),
        ("title:惑星 body:銀河", 357 * 797),
    ] {
        let oracle: Vec<_> = (0..n)
            .rev()
            .filter(|i| period != 0 && i % period == 0)
            .map(|i| i as i64 + 1)
            .collect();
        let mut q = SearchOptions {
            search: term.to_string(),
            now: EPOCH,
            ..Default::default()
        };
        let hits = db.list(&q)?;
        assert_eq!(
            hits.iter().map(|a| a.id).collect::<Vec<_>>(),
            oracle,
            "{term}"
        );
        q.limit = Some(50);
        sample(term, || {
            assert_eq!(db.list(&q)?.len(), oracle.len().min(50));
            Ok(())
        })?;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let bg = cancel.clone();
    let job = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5));
        bg.store(true, Ordering::Relaxed);
        Instant::now()
    });
    let stopped = db.list_with_cancel(
        &SearchOptions {
            search: "body:/not_existing_complex_zzz/".into(),
            ..Default::default()
        },
        cancel,
    );
    let elapsed = ms(job.join().expect("timer"));
    println!(
        "cancellation: signal-to-return={elapsed:.2}ms interrupted={}",
        matches!(stopped, Err(perch_storage::Error::Cancelled))
    );
    db.check()?;
    Ok(())
}

fn main() -> BenchResult<()> {
    let mut args = std::env::args().skip(1);
    let first = args.next().unwrap_or_else(|| "1000".into());
    if first == "--rules" {
        return rules_sample();
    }
    if matches!(first.as_str(), "--measure" | "--bulk" | "--tags") {
        let path = std::path::PathBuf::from(args.next().ok_or("Missing fixture DB")?);
        let size = args
            .next()
            .ok_or("Missing fixture size")?
            .parse::<usize>()?;
        if !path
            .parent()
            .is_some_and(|dir| dir.join("PERCH-SYNTHETIC").is_file())
        {
            return Err("Only a generated fixture may be benchmarked".into());
        }
        let reader = Store::reader(&path)?;
        assert_eq!(reader.stats()?.articles, size as i64);
        if matches!(first.as_str(), "--bulk" | "--tags") {
            let temp = Builder::new().prefix("perch-bulk-").tempdir_in("target")?;
            let cloned = temp.path().join("bulk.db");
            let raw = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            raw.backup("main", &cloned, None::<fn(rusqlite::backup::Progress)>)?;
            drop(raw);
            let result = Store::open(&cloned)?;
            if first == "--tags" {
                return tags_sample(&result, &cloned, size);
            }
            return bulk(&result, size, 20);
        }
        return query_bench(&reader, &path, size);
    }
    let prepare = first == "--prepare";
    let staging = if prepare {
        let dir = std::path::PathBuf::from(args.next().ok_or("Missing new fixture directory")?);
        std::fs::create_dir(&dir)?;
        for n in [300_000, 1_000_000] {
            let subdir = dir.join(n.to_string());
            std::fs::create_dir(&subdir)?;
            std::fs::write(
                subdir.join("PERCH-SYNTHETIC"),
                b"Generated by perch-storage profile example\n",
            )?;
        }
        Some(dir)
    } else {
        None
    };
    let max = if prepare {
        1_000_000
    } else {
        first.parse::<usize>()?
    };
    if !STEPS.iter().any(|&(n, _)| n == max) {
        return Err("Expected 1000, 50000, 300000 or 1000000".into());
    }
    let dir = if prepare {
        None
    } else {
        Some(
            Builder::new()
                .prefix("perch-profile-")
                .tempdir_in(std::env::current_dir()?.join("target"))?,
        )
    };
    let path = if let Some(dir) = &dir {
        dir.path().join("benchmark.db")
    } else {
        staging.as_ref().unwrap().join("1000000/perch.db")
    };
    let db = Store::open(&path)?;
    let mut feeds = Vec::new();
    let mut prev = 0;
    let mut bytes = 0;
    let mut total_ms = 0.0;
    for (n, count) in STEPS {
        for j in feeds.len()..count {
            feeds.push(db.add_feed(&Feed {
                url: format!("https://bench.invalid/feed/{j}"),
                folder: format!("news/{}", j % 10),
                ..Default::default()
            })?);
        }
        let t = Instant::now();
        for start in (prev..n).step_by(BATCH) {
            let page: Vec<_> = (start..start + BATCH).map(fixture).collect();
            bytes += page.iter().map(|e| e.body.len()).sum::<usize>();
            let f = start / BATCH % count;
            let report = db.ingest(feeds[f], &page, EPOCH + start as i64)?;
            assert_eq!(report.new.len(), BATCH);
            let second = db.ingest(feeds[(f + 1) % count], &page[..5], EPOCH + start as i64)?;
            assert_eq!(second.new_sources.len(), 5);
            if (start + BATCH).is_multiple_of(10000) {
                println!(
                    "... {} rows built in {:.0} ms",
                    start + BATCH,
                    total_ms + ms(t)
                );
                std::io::stdout().flush()?;
            }
        }
        total_ms += ms(t);
        println!(
            "=== N={n} feeds={count} body_bytes={bytes} cumulative_ingest_ms={total_ms:.1} ==="
        );
        if let Some(staging) = &staging {
            if n >= 300_000 {
                let all: Vec<i64> = (1..=n as i64).collect();
                configure(&db, &all)?;
                if n == 300_000 {
                    let raw = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                    let path = staging.join("300000/perch.db");
                    raw.backup("main", path, None::<fn(rusqlite::backup::Progress)>)?;
                }
                println!("Ready for profile {n}");
                std::io::stdout().flush()?;
            }
        } else {
            run(&db, &path, n)?;
        }
        prev = n;
        if n == max {
            break;
        }
    }
    Ok(())
}
