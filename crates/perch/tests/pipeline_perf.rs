//! Optional standalone release probes. All HTTP endpoints are loopback and all
//! DBs are synthetic. Timings are not assertions on a shared development host.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use perch_core::{Action, Clock, Rule, RuleSet, Trigger};
use perch_storage::{Entry, Feed, Store};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

fn timing(label: &str, values: &mut [Duration]) {
    values.sort_unstable();
    let metric = |q: f64| {
        values[((q * values.len() as f64).ceil() as usize).max(1) - 1].as_secs_f64() * 1000.0
    };
    println!(
        "{label}: n={} p50={:.3} p95={:.3} max={:.3} ms",
        values.len(),
        metric(0.50),
        metric(0.95),
        metric(1.0)
    );
}

fn rss(size: usize, pad: bool) -> String {
    let mut doc = r#"<rss version="2.0"><channel><title>Bench Feed</title>"#.to_owned();
    const WORDS: [&str; 7] = [
        "京都と山",
        "distributed queue",
        "日本語の検索",
        "seasonal reading",
        "SQLite trees",
        "青い空と川",
        "control plane and commit",
    ];
    for i in 0..size {
        let body = if pad {
            WORDS[i % WORDS.len()].repeat(150)
        } else {
            "A short story.".to_owned()
        };
        doc.push_str(&format!(
            "<item><guid isPermaLink=\"false\">sample-{i}</guid><title>Batch {i} {}</title><link>https://pipeline.invalid/article/{i}</link><description>{body}</description></item>",
            WORDS[i % WORDS.len()],
        ));
    }
    doc.push_str("</channel></rss>");
    doc
}

#[test]
#[ignore = "20 release iterations for parse, read/resolve, rule evaluation, state commit, and deduplicated ingest"]
fn release_hundred_article_pipeline() {
    let file = rss(100, true);
    let rules = (0..50)
        .map(|i| Rule {
            id: format!("r{i}"),
            name: format!("Rule {i}"),
            enabled: true,
            condition: if i % 10 == 0 {
                "title:Batch".into()
            } else {
                format!("title:absent{i}")
            },
            on: vec![Trigger::Manual],
            actions: vec![
                Action::AddScore { value: 1 },
                Action::AddTag {
                    tag: format!("tag{i}"),
                },
            ],
        })
        .collect::<Vec<_>>();
    let rules = RuleSet::compile(&rules).unwrap();
    let clock = Clock::new(100, "UTC").unwrap();
    let (mut parsing, mut first_ingest, mut duplicate, mut resolve, mut rule_calc, mut commit) =
        (vec![], vec![], vec![], vec![], vec![], vec![]);
    for index in 0..21 {
        let profile = tempfile::tempdir().unwrap();
        let db = Store::open(profile.path().join("perch.db")).unwrap();
        let first = db
            .add_feed(&Feed {
                url: "https://pipeline.invalid/first".into(),
                ..Feed::default()
            })
            .unwrap();
        let second = db
            .add_feed(&Feed {
                url: "https://pipeline.invalid/second".into(),
                ..Feed::default()
            })
            .unwrap();

        let stamp = Instant::now();
        let parsed =
            perch_fetch::parse(file.as_bytes(), "https://pipeline.invalid/feed", None).unwrap();
        let parsed_in = stamp.elapsed();
        assert_eq!(parsed.entries.len(), 100);
        let entries = parsed
            .entries
            .into_iter()
            .map(|e| Entry {
                external_id: e.external_id,
                title: e.title,
                url: e.url.unwrap_or_default(),
                body: e.body,
                summary: e.summary,
                author: e.author,
                published: e.published,
                ..Entry::default()
            })
            .collect::<Vec<_>>();
        let stamp = Instant::now();
        let initial = db.ingest(first, &entries, 10).unwrap();
        let saved = stamp.elapsed();
        assert_eq!(initial.new.len(), 100);

        let stamp = Instant::now();
        let duplicates = db.ingest(second, &entries, 11).unwrap();
        let dedup_in = stamp.elapsed();
        assert!(duplicates.new.is_empty());
        assert_eq!(db.stats().unwrap().entries, 200);
        assert_eq!(db.stats().unwrap().articles, 100);

        let stamp = Instant::now();
        let inputs = initial
            .new
            .iter()
            .map(|&id| (id, db.documents(id, true).unwrap(), db.manual(id).unwrap()))
            .collect::<Vec<_>>();
        let resolved = stamp.elapsed();
        let stamp = Instant::now();
        let effects = inputs
            .iter()
            .map(|(id, docs, manual)| {
                (
                    *id,
                    rules
                        .evaluate_at(docs, manual, Trigger::Manual, &clock)
                        .unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let evaluated = stamp.elapsed();
        assert!(effects.iter().all(|(_, effect)| effect.score == 5));
        let stamp = Instant::now();
        let count = db.apply_effects(&effects, 12, true).unwrap();
        let committed = stamp.elapsed();
        assert_eq!(count, 100);
        db.check().unwrap();

        if index != 0 {
            parsing.push(parsed_in);
            first_ingest.push(saved);
            duplicate.push(dedup_in);
            resolve.push(resolved);
            rule_calc.push(evaluated);
            commit.push(committed);
        }
    }
    for (label, values) in [
        ("parse-100", &mut parsing),
        ("new-100-dedup-index-commit", &mut first_ingest),
        ("duplicate-100-store-second-delivery", &mut duplicate),
        ("resolve-100-db-docs-and-manual", &mut resolve),
        ("evaluate-50-rules-on-100-articles", &mut rule_calc),
        ("commit-100-undoable-effects", &mut commit),
    ] {
        timing(label, values.as_mut_slice());
    }
}

fn cli(binary: &Path, profile: &Path, args: &[&str]) -> Value {
    let out: Output = Command::new(binary)
        .args(["--profile", "default", "--config-dir"])
        .arg(profile.join("config"))
        .arg("--data-dir")
        .arg(profile.join("data"))
        .args(["--format", "json", "--non-interactive"])
        .args(args)
        .env_remove("PERCH_CACHE_DIR")
        .env_remove("PERCH_STATE_DIR")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?} {} {}",
        args,
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
            .chars()
            .take(500)
            .collect::<String>()
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
#[ignore = "Release loopback workload: 1000 subscriptions, actual 200/304 refresh and 20 saved searches"]
fn release_thousand_subscription_loopback() {
    let binary = std::env::var_os("PERCH_RUNTIME_RELEASE")
        .map(std::path::PathBuf::from)
        .unwrap()
        .canonicalize()
        .unwrap();
    let config = tempfile::tempdir().unwrap();
    let profile = config.path();
    fs::create_dir(profile.join("config")).unwrap();
    fs::create_dir(profile.join("data")).unwrap();
    fs::write(
        profile.join("config/config.toml"),
        "[general]\nremember_ui=false\n[refresh]\nstartup=false\nconcurrency=16\nper_host=16\nhost_interval='1ms'\n[network.proxy]\nmode='off'\n[notifications]\nenabled=false\n",
    ).unwrap();
    let saved = (0..20)
        .map(|i| format!("[[searches]]\nid='s{i}'\nname='Saved {i}'\nquery='title:Batch'\n"))
        .collect::<String>();
    fs::write(
        profile.join("config/searches.toml"),
        format!("schema_version=1\n{saved}"),
    )
    .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let successful = Arc::new(AtomicUsize::new(0));
    let cached = Arc::new(AtomicUsize::new(0));
    let response = Arc::new(rss(1, false));
    let mut servers = Vec::new();
    let mut addresses = Vec::new();
    // Exercise global admission without bypassing the one-request-per-second
    // safety floor on any given host. All 64 hosts are still loopback IPs.
    for octet in 1..=64 {
        let listener = runtime
            .block_on(TcpListener::bind((
                std::net::Ipv4Addr::new(127, 0, 0, octet),
                0,
            )))
            .unwrap();
        addresses.push(listener.local_addr().unwrap());
        let (success_counter, cached_counter, response) =
            (successful.clone(), cached.clone(), response.clone());
        servers.push(runtime.spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let (fresh, hit, body) = (success_counter.clone(), cached_counter.clone(), response.clone());
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                while request.len() < 8192 {
                    let Ok(n) = stream.read(&mut buf).await else { return };
                    if n == 0 { return }
                    request.extend_from_slice(&buf[..n]);
                    if request.windows(4).any(|w| w == b"\r\n\r\n") { break }
                }
                let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
                let bytes = if request.contains("if-none-match: \"fixture\"") {
                    hit.fetch_add(1, Ordering::Relaxed);
                    "HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n".to_owned()
                } else {
                    fresh.fetch_add(1, Ordering::Relaxed);
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n{}", body.len(), body)
                };
                let _ = stream.write_all(bytes.as_bytes()).await;
            });
        }
        }));
    }
    let addr = addresses[0];
    let db = Store::open(profile.join("data/perch.db")).unwrap();
    db.atomic::<_, perch_storage::Error>(|db| {
        for i in 0..1000 {
            db.add_feed(&Feed {
                url: format!("http://{}/feed/{i}", addresses[i % addresses.len()]),
                ..Feed::default()
            })?;
        }
        Ok(())
    })
    .unwrap();
    drop(db);
    let start = Instant::now();
    let first = cli(&binary, profile, &["update", "--all"]);
    println!(
        "refresh-1000-200 wall_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(first.as_array().unwrap().len(), 1000);
    assert_eq!(successful.load(Ordering::Relaxed), 1000);
    let start = Instant::now();
    let second = cli(&binary, profile, &["update", "--all"]);
    println!(
        "refresh-1000-304 wall_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(second.as_array().unwrap().len(), 1000);
    assert_eq!(cached.load(Ordering::Relaxed), 1000);
    let etag = perch_fetch::Options {
        proxy: Some("off".into()),
        etag: Some("\"fixture\"".into()),
        ..perch_fetch::Options::default()
    };
    let mut latency = Vec::new();
    for i in 0..21 {
        let now = Instant::now();
        let response = runtime
            .block_on(perch_fetch::fetch(&format!("http://{addr}/probe"), &etag))
            .unwrap();
        assert_eq!(response.status, 304);
        if i > 0 {
            latency.push(now.elapsed());
        }
    }
    timing("loopback-304-client-no-db", latency.as_mut_slice());
    let start = Instant::now();
    for i in 0..20 {
        let hits = cli(
            &binary,
            profile,
            &["search", &format!("search:s{i}"), "--count"],
        );
        assert_eq!(
            hits["count"], 1,
            "duplicates collapse into one logical result"
        );
    }
    println!(
        "20-saved-searches-independent-cli wall_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(
        Store::reader(profile.join("data/perch.db"))
            .unwrap()
            .stats()
            .unwrap()
            .entries,
        1000
    );
    for server in servers {
        server.abort();
    }
}
