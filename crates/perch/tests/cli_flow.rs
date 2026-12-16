use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::Duration,
};

use serde_json::Value;
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_perch");

struct Profile {
    _temp: TempDir,
    config: PathBuf,
    data: PathBuf,
}
impl Profile {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        Self {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
            _temp: temp,
        }
    }
    fn loopback_only(&self) {
        fs::create_dir_all(&self.config).unwrap();
        let path = self.config.join("config.toml");
        let contents = if path.exists() {
            let defaults = fs::read_to_string(&path).unwrap();
            assert!(defaults.contains("mode = \"system\""));
            defaults.replace("mode = \"system\"", "mode = \"off\"")
        } else {
            "schema_version = 1\n[network.proxy]\nmode = \"off\"\n".into()
        };
        fs::write(path, contents).unwrap();
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(BINARY)
            .env_remove("PERCH_PROFILE")
            .env_remove("PERCH_STATE_DIR")
            .env_remove("PERCH_CACHE_DIR")
            .arg("--config-dir")
            .arg(&self.config)
            .arg("--data-dir")
            .arg(&self.data)
            .args(["--format", "json", "--non-interactive"])
            .args(args)
            .output()
            .unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

struct Fixture {
    url: String,
    worker: Option<std::thread::JoinHandle<Vec<String>>>,
}
impl Fixture {
    fn run(expected: u32) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let start = std::time::Instant::now();
            while seen.len() < expected as usize && start.elapsed() < Duration::from_secs(20) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                // Accepted Winsock sockets can inherit nonblocking mode. A
                // read timeout alone does not wait for the request in that mode.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut header = Vec::new();
                let mut byte = [0u8; 1];
                while header.len() < 16384 && stream.read_exact(&mut byte).is_ok() {
                    header.push(byte[0]);
                    if header.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                let input = String::from_utf8_lossy(&header).to_ascii_lowercase();
                seen.push(input.clone());
                if input.contains("if-none-match: \"fixture-1\"") {
                    stream.write_all(b"HTTP/1.1 304 Not Modified\r\nETag: \"fixture-1\"\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    let body = format!(
                        r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0"><channel><title>Test feed</title><link>http://{addr}/</link>
<description>Local test fixture</description><item><title>日本語の C# と .NET</title>
<guid isPermaLink="false">fixture-one</guid><link>http://{addr}/article</link>
<description>検索する内容</description></item></channel></rss>"#
                    );
                    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml; charset=utf-8\r\nContent-Length: {}\r\nETag: \"fixture-1\"\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                }
            }
            seen
        });
        Self {
            url: format!("http://{addr}/feed"),
            worker: Some(handle),
        }
    }
    fn finish(mut self) -> Vec<String> {
        self.worker.take().unwrap().join().unwrap()
    }
}

#[test]
fn fetched_searchable_and_restorable_across_real_cli_processes() {
    let source = Profile::new();
    let feed = Fixture::run(2);
    assert_eq!(
        source.json(&["config", "init", "--full"])["initialized"],
        true
    );
    source.loopback_only();
    assert_eq!(
        source.json(&["feed", "add", &feed.url, "--folder", "Engineering/News"])["added"],
        1
    );
    let results = source.json(&["search", "日本 AND .NET"]);
    assert_eq!(results.as_array().unwrap().len(), 1);
    let id = results[0]["id"].as_i64().unwrap().to_string();
    assert_eq!(source.json(&["unread"])["unread"], 1);
    source.json(&["article", "read", &id]);
    source.json(&["article", "star", &id]);
    source.json(&["article", "later", &id]);
    source.json(&["article", "tag", "personal", &id]);
    source.json(&["article", "undo"]);
    source.json(&["article", "redo"]);
    assert_eq!(source.json(&["unread"])["unread"], 0);
    let status = source.json(&["update", "--all"]);
    assert_eq!(status[0]["status"], "304");
    assert!(feed.finish()[1].contains("if-none-match: \"fixture-1\""));

    let opml = source._temp.path().join("subscriptions.opml");
    let export = source.run(&["export", path(&opml)]);
    assert!(
        export.status.success(),
        "{}",
        String::from_utf8_lossy(&export.stderr)
    );
    let preview = source.json(&["import", path(&opml), "--dry-run"]);
    assert_eq!(preview["duplicates"], 1);

    let backup = source._temp.path().join("roundtrip.db");
    source.json(&["backup", "create", path(&backup)]);
    let restored = Profile::new();
    assert_eq!(
        restored.json(&["backup", "restore", path(&backup), "--yes"])["restored"],
        true
    );
    let got = restored.json(&["article", "show", &id]);
    assert_eq!(got["starred"], true);
    assert_eq!(got["read_later"], true);
    assert_eq!(got["tags"][0], "personal");
    assert_eq!(restored.json(&["database", "check"])["integrity"], "ok");
}

#[test]
fn configuration_errors_read_only_and_no_leaking_obvious_secrets() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.config).unwrap();
    let invalid = profile.config.join("config.toml");
    fs::write(&invalid, b"[foo]\ninvalid='x'\n").unwrap();
    assert_eq!(profile.run(&["config", "validate"]).status.code(), Some(3));
    assert!(!profile.data.join("perch.db").exists());
    assert_eq!(
        profile
            .run(&["feed", "add", "https://example.test/feed", "--offline"])
            .status
            .code(),
        Some(3)
    );
    fs::remove_file(invalid).unwrap();
    assert_eq!(
        profile
            .run(&[
                "--read-only",
                "feed",
                "add",
                "https://example.test/feed",
                "--offline"
            ])
            .status
            .code(),
        Some(2)
    );
    assert!(!profile.data.join("perch.db").exists());
    let attempted = profile.run(&[
        "feed",
        "add",
        "https://example.test/feed?token=private-test-value",
        "--offline",
    ]);
    assert_eq!(attempted.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&attempted.stderr).contains("private-test-value"));
    assert!(!profile.data.join("perch.db").exists());
}

#[test]
fn rules_respect_manual_overrides_and_do_not_accumulate_scores() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.config).unwrap();
    fs::write(profile.config.join("rules.toml"),r#"
schema_version=1
[[rules]]
id="technical"
name="Technical books"
condition='title:"C#"'
actions=[{type="add_tag",tag="development"},{type="add_score",value=10},{type="star"},{type="notify"}]
"#).unwrap();
    profile.loopback_only();
    let feed = Fixture::run(1);
    profile.json(&["feed", "add", &feed.url]);
    feed.finish();
    let rows = profile.json(&["search", "tag:development"]);
    let id = rows[0]["id"].as_i64().unwrap().to_string();
    assert_eq!(rows[0]["score"], 10);
    assert_eq!(rows[0]["starred"], true);
    let preview = profile.json(&["rule", "test"]);
    assert_eq!(preview[0]["matched"][0], "technical");
    assert_eq!(preview[0]["notification"], false);
    profile.json(&["article", "star", &id, "--off"]);
    profile.json(&["rule", "apply", "--yes"]);
    profile.json(&["rule", "apply", "--yes"]);
    let article = profile.json(&["article", "show", &id]);
    assert_eq!(article["score"], 10);
    assert_eq!(article["starred"], false);
    assert_eq!(article["tags"][0], "development");
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn per_feed_diagnostic_settings_cli_accepts_values_and_rejects_invalid_input() {
    let profile = Profile::new();
    profile.json(&["feed", "add", "https://fixture.invalid/rss", "--offline"]);
    profile.json(&[
        "feed",
        "edit",
        "1",
        "--setting",
        "stale_after=\"2h\"",
        "--setting",
        "surge_threshold=17",
    ]);
    let show = profile.json(&["feed", "show", "1"]);
    assert_eq!(show["settings"]["stale_after"], "2h");
    assert_eq!(show["settings"]["surge_threshold"], 17);
    for value in [
        "stale_after=\"-1h\"",
        "stale_after=2",
        "surge_threshold=-1",
        "surge_threshold=4294967296",
        "surge_threshold=\"17\"",
    ] {
        assert_eq!(
            profile
                .run(&["feed", "edit", "1", "--setting", value])
                .status
                .code(),
            Some(2)
        );
    }
    profile.json(&[
        "feed",
        "edit",
        "1",
        "--setting",
        "stale_after=inherit",
        "--setting",
        "surge_threshold=inherit",
    ]);
    let show = profile.json(&["feed", "show", "1"]);
    assert!(show["settings"].get("stale_after").is_none());
    assert!(show["settings"].get("surge_threshold").is_none());
}
fn serve_responses(responses: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let task = std::thread::spawn(move || {
        let mut processed = Vec::new();
        for response in responses {
            let start = std::time::Instant::now();
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            start.elapsed() < Duration::from_secs(12),
                            "expected fixture request"
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut prefix = Vec::new();
            let mut byte = [0u8; 1];
            while !prefix.ends_with(b"\r\n\r\n") && prefix.len() < 16_384 {
                stream.read_exact(&mut byte).unwrap();
                prefix.push(byte[0]);
            }
            processed.push(String::from_utf8(prefix).unwrap());
            stream.write_all(&response).unwrap();
        }
        // No subsequent request is permitted in these tests. Fail fast with
        // connection refused rather than dwell on an unserviced listener.
        processed
    });
    (format!("http://{addr}"), task)
}

fn episode(status: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[test]
fn cli_reload_honors_expires_ttl_and_retry_after_even_when_forced() {
    let profile = Profile::new();
    profile.loopback_only();
    let expires =
        (chrono::Utc::now() + chrono::Duration::minutes(29)).format("%a, %d %b %Y %H:%M:%S GMT");
    let feed = r#"<rss version="2.0"><channel><title>Timer fixture</title><ttl>18</ttl><item><title>Article fixture</title></item></channel></rss>"#;
    let (server, worker) = serve_responses(vec![
        episode(
            "200 OK",
            &format!("Expires: {expires}\r\nETag: \"initial\"\r\n"),
            feed,
        ),
        episode("429 Too Many Requests", "Retry-After: 3600\r\n", ""),
    ]);
    let feed_url = format!("{server}/feed");
    profile.json(&["feed", "add", &feed_url, "--offline"]);
    profile.json(&["feed", "edit", "1", "--setting", "interval=\"manual\""]);
    let out = profile.json(&["update", "--feed", "1"]);
    assert_eq!(out[0]["status"], "200");
    assert_eq!(
        profile.json(&["feed", "show", "1"])["next_fetch"],
        Value::Null
    );
    profile.json(&["feed", "edit", "1", "--setting", "interval=\"15m\""]);
    let report = profile.json(&["feed", "show", "1"]);
    let deadline = report["next_fetch"].clone();
    assert_eq!(report["next_fetch_reason"], "HTTP cache freshness");
    assert!(deadline.is_string());
    fs::write(
        profile.config.join("config.toml"),
        "[network.proxy]\nmode=\"off\"\n[refresh]\ninterval=\"5m\"\n",
    )
    .unwrap();
    profile.json(&["feed", "edit", "1", "--setting", "interval=inherit"]);
    assert_eq!(profile.json(&["feed", "show", "1"])["next_fetch"], deadline);
    assert_eq!(profile.json(&["update"]), serde_json::json!([]));

    let forced = profile.run(&["update", "--feed", "1", "--force"]);
    let status: Value = serde_json::from_slice(&forced.stdout).unwrap();
    assert_eq!(status[0]["status"], "429");
    assert_eq!(
        profile.json(&["feed", "show", "1"])["next_fetch_reason"],
        "server Retry-After"
    );
    assert_eq!(
        profile.json(&["update", "--feed", "1", "--force"]),
        serde_json::json!([])
    );
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(!requests[1].to_ascii_lowercase().contains("if-none-match"));
}

#[test]
fn cli_applies_only_previously_verified_permanent_redirect() {
    let profile = Profile::new();
    profile.loopback_only();
    let feed = r#"<rss version="2.0"><channel><title>Moved fixture</title><item><title>Article fixture</title></item></channel></rss>"#;
    let (server, worker) = serve_responses(vec![
        episode("308 Permanent Redirect", "Location: /moved\r\n", ""),
        episode("200 OK", "", feed),
    ]);
    let feed_url = format!("{server}/start");
    let moved_url = format!("{server}/moved");
    profile.json(&["feed", "add", &feed_url, "--offline"]);
    assert_eq!(
        profile.run(&["feed", "apply-move", "1"]).status.code(),
        Some(2)
    );
    profile.json(&["update", "--feed", "1"]);
    let row = profile.json(&["feed", "show", "1"]);
    assert_eq!(row["pending_move"], moved_url);
    assert_eq!(row["url"], feed_url);
    assert_eq!(profile.json(&["feed", "apply-move", "1"])["url"], moved_url);
    assert_eq!(
        profile.json(&["feed", "show", "1"])["pending_move"],
        Value::Null
    );
    let seen = worker.join().unwrap();
    assert!(seen[0].starts_with("GET /start "));
    assert!(seen[1].starts_with("GET /moved "));
}
