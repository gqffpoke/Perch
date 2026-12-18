//! Public CLI calls against an isolated synthetic profile.
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use perch_storage::{Entry, Feed, Store};
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_perch");
const TITLE: &str = "  =SUM(1,2)　「日本語」,\"quote\"\n次の行 😀";
const NOW: i64 = 1_799_000_000_000;

struct Profile {
    root: tempfile::TempDir,
    config: PathBuf,
    data: PathBuf,
}

impl Profile {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let data = root.path().join("data");
        Self { root, config, data }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_remove("PERCH_STARTUP_TIMINGS")
            .env_remove("PERCH_CACHE_DIR")
            .env_remove("PERCH_STATE_DIR")
            .env("NO_COLOR", "1")
            .args(["--profile", "default", "--config-dir"])
            .arg(&self.config)
            .arg("--data-dir")
            .arg(&self.data)
            .current_dir(self.root.path())
            .stdin(Stdio::null());
        cmd
    }

    fn config(&self, content: &str) {
        fs::create_dir_all(&self.config).unwrap();
        fs::write(self.config.join("config.toml"), content).unwrap();
    }

    fn out(&self, format: &str, args: &[&str]) -> Output {
        self.command()
            .args(["--non-interactive", "--format", format])
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        parsed(&check(self.out("json", args), 0, ""))
    }

    fn fixture(&self) -> (i64, i64, i64) {
        fs::create_dir_all(&self.data).unwrap();
        let db = Store::open(self.data.join("perch.db")).unwrap();
        let first = db
            .add_feed(&Feed {
                title: "折り紙「編集部」".into(),
                url: "https://phase5.invalid/feed".into(),
                folder: "科学/日本語".into(),
                ..Feed::default()
            })
            .unwrap();
        let second = db
            .add_feed(&Feed {
                title: "Wire copy".into(),
                url: "https://phase5.invalid/copy".into(),
                ..Feed::default()
            })
            .unwrap();
        let item = Entry {
            external_id: Some("text-001".into()),
            title: TITLE.into(),
            url: "https://phase5.invalid/story".into(),
            summary: "ニュース".into(),
            body: "日本語と CRLF".into(),
            published: Some(NOW - 1000),
            ..Entry::default()
        };
        let id = db
            .ingest(first, std::slice::from_ref(&item), NOW)
            .unwrap()
            .new[0];
        db.ingest(second, &[item], NOW).unwrap();
        (first, second, id)
    }
}

fn check(out: Output, code: i32, diagnostic: &str) -> Output {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(code),
        "{stderr}\n{}",
        String::from_utf8_lossy(&out.stdout)
            .chars()
            .take(500)
            .collect::<String>()
    );
    if diagnostic.is_empty() {
        assert!(stderr.is_empty(), "{stderr}");
    } else {
        assert!(
            stderr.to_lowercase().contains(&diagnostic.to_lowercase()),
            "{stderr}"
        );
    }
    out
}

fn parsed(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap()
}

fn utf8(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn generated_help_matches_every_registered_command() {
    let markdown = include_str!("../../../docs/user/cli.md").replace("\r\n", "\n");
    let entries: Vec<_> = markdown.split("\n## ").skip(1).collect();
    assert!(entries.len() >= 49);
    let profile = Profile::new();
    let mut documented = std::collections::BTreeSet::new();
    let mut registered = std::collections::BTreeSet::from(["perch".to_owned()]);
    for entry in entries {
        let (heading, text) = entry.split_once('\n').unwrap();
        let name = heading.trim_matches('\x60');
        assert!(documented.insert(name.to_owned()), "duplicate {name}");
        let expected = text
            .trim()
            .strip_prefix("\x60\x60\x60text\n")
            .unwrap()
            .strip_suffix("\n\x60\x60\x60")
            .unwrap();
        let out = check(
            profile
                .command()
                .args(name.split_whitespace().skip(1))
                .arg("--help")
                .output()
                .unwrap(),
            0,
            "",
        );
        let raw = utf8(&out.stdout).replace("Usage: perch.exe", "Usage: perch");
        let normalized: Vec<_> = raw
            .lines()
            .map(str::trim_end)
            .filter(|line| {
                let flag = line.trim_start();
                !(name != "perch"
                    && [
                        "--profile",
                        "--config-dir",
                        "--data-dir",
                        "--portable",
                        "--read-only",
                        "--non-interactive",
                        "--format",
                        "-h, --help",
                    ]
                    .iter()
                    .any(|prefix| flag.starts_with(prefix)))
            })
            .collect();
        let actual = normalized.join("\n");
        assert_eq!(
            actual.trim().trim_end_matches("\nOptions:").trim_end(),
            expected,
            "{name}"
        );
        if let Some((_, tail)) = raw.split_once("\nCommands:\n") {
            for command in tail.lines().take_while(|line| !line.trim().is_empty()) {
                let leaf = command.split_whitespace().next().unwrap();
                if leaf != "help" {
                    registered.insert(format!("{name} {leaf}"));
                }
            }
        }
    }
    assert_eq!(documented, registered, "generated docs need regeneration");
    for shell in ["powershell", "bash", "zsh", "fish", "elvish"] {
        let out = check(profile.out("json", &["completions", shell]), 0, "");
        assert!(
            out.stdout.len() > 256 && utf8(&out.stdout).contains("perch"),
            "{shell}"
        );
    }
    assert!(!profile.data.exists() && !profile.config.exists());
}

#[test]
fn non_tty_editor_and_oauth_never_start_interactive_work() {
    let profile = Profile::new();
    profile.config("schema_version = 1\n");
    let started = profile
        .command()
        .env(
            "VISUAL",
            profile.root.path().join("editor-must-never-launch"),
        )
        .args(["config", "edit", "rules"])
        .output()
        .unwrap();
    let actual = check(started, 2, "requires an interactive terminal");
    assert!(actual.stdout.is_empty());
    assert!(!profile.config.join("rules.toml").exists());
    let out = check(
        profile
            .command()
            .args(["feed", "authenticate", "nonexistent-dummy", "--device"])
            .output()
            .unwrap(),
        2,
        "requires an interactive terminal",
    );
    assert!(out.stdout.is_empty() && !profile.data.exists());
}

#[test]
fn five_formats_keep_structural_escaping_and_dates_at_process_boundary() {
    let profile = Profile::new();
    let (feed, _, id) = profile.fixture();
    let feed = feed.to_string();
    let id = id.to_string();
    let args = ["article", "list", "--feed", &feed];
    let json = profile.json(&args);
    let row = &json[0];
    assert_eq!(row["title"], TITLE);
    assert_eq!(row["id"].to_string(), id);
    assert_eq!(row["feed_id"].to_string(), feed);
    assert_eq!(row["read_later"], false);
    assert!(row.get("readLater").is_none());
    for (key, expected) in [("time", NOW), ("published", NOW - 1000), ("updated", NOW)] {
        let fixed = chrono::DateTime::parse_from_rfc3339(row[key].as_str().unwrap()).unwrap();
        assert_eq!(fixed.timestamp_millis(), expected, "{key}");
    }
    let jsonl = check(profile.out("jsonl", &args), 0, "");
    let lines: Vec<_> = utf8(&jsonl.stdout).lines().collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(serde_json::from_str::<Value>(lines[0]).unwrap(), *row);
    for format in ["table", "plain"] {
        let rendered = check(profile.out(format, &args), 0, "");
        let output = utf8(&rendered.stdout);
        assert!(output.contains("日本語"), "{format}");
        assert!(output.contains("\\n次の行"), "{format}");
        assert_eq!(
            output.lines().count(),
            if format == "table" { 2 } else { 1 }
        );
        assert_eq!(output.starts_with("feed_id"), format == "table");
    }
    let csv = check(profile.out("csv", &args), 0, "");
    let mut parser = csv::Reader::from_reader(csv.stdout.as_slice());
    let head = parser.headers().unwrap().clone();
    let idx = head.iter().position(|f| f == "title").unwrap();
    let rows = parser.records().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(&rows[0][idx], format!("'{TITLE}"));
    assert!(utf8(&csv.stdout).contains("\"\"quote\"\""));
    assert_eq!(profile.json(&["search", "ニュース", "--count"])["count"], 1);
    assert_eq!(
        profile.json(&["search", "title:nothing", "--count"])["count"],
        0
    );
    assert_eq!(profile.json(&["unread"])["unread"], 1);
    let shown = profile.json(&["article", "show", &id]);
    assert_eq!(shown["read_at"], Value::Null);
    assert_eq!(shown["entry"]["published"], row["published"]);
}

#[test]
fn representative_dispatch_checks_consent_state_and_no_clobber() {
    let profile = Profile::new();
    let (feed, _, id) = profile.fixture();
    let feed = feed.to_string();
    let id = id.to_string();
    let dir = profile.root.path();
    assert_eq!(profile.json(&["config", "validate"])["valid"], true);
    assert_eq!(profile.json(&["config", "init"])["initialized"], true);
    assert!(profile.json(&["config", "schema"]).is_object());
    let defaults = check(
        profile.out("plain", &["config", "show", "--defaults"]),
        0,
        "",
    );
    assert!(utf8(&defaults.stdout).contains("[general]"));
    let doctor = profile.json(&["doctor"]);
    assert_eq!(doctor["name"], "Perch");
    assert_eq!(doctor["database_exists"], true);

    let new = profile.json(&[
        "feed",
        "add",
        "https://phase5.invalid/queued",
        "--offline",
        "--title",
        "Queue",
    ]);
    assert_eq!(new["queued"], true);
    let new_id = new["id"].as_i64().unwrap().to_string();
    assert!(
        !profile
            .out("json", &["feed", "folder", "add", "雑誌"])
            .status
            .success()
    );
    profile.json(&[
        "feed", "edit", &feed, "--folder", "雑誌", "--pinned", "true",
    ]);
    assert_eq!(
        profile.json(&["feed", "folder", "rename", "雑誌", "資料"])["path"],
        "資料"
    );
    assert_eq!(profile.json(&["feed", "show", &feed])["folder"], "資料");
    assert_eq!(profile.json(&["feed", "show", &feed])["pinned"], true);
    assert!(
        !profile
            .json(&["feed", "folder", "list"])
            .as_array()
            .unwrap()
            .is_empty()
    );
    profile.json(&["feed", "folder", "remove", "資料", "--unfile"]);
    assert_eq!(profile.json(&["feed", "show", &feed])["folder"], "");
    profile.json(&["feed", "pause", &feed]);
    assert_eq!(profile.json(&["feed", "show", &feed])["paused"], true);
    profile.json(&["feed", "resume", &feed]);
    assert_eq!(profile.json(&["feed", "show", &feed])["paused"], false);
    check(
        profile.out("json", &["feed", "remove", &new_id, "--permanent"]),
        2,
        "requires --yes",
    );
    profile.json(&["feed", "remove", &new_id]);
    let listed = profile.json(&["feed", "list"]);
    assert!(
        !listed
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == new["id"])
    );
    let archived = profile.json(&["feed", "list", "--archived"]);
    assert!(
        archived
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == new["id"] && row["archived"] == true)
    );
    profile.json(&["feed", "remove", &new_id, "--permanent", "--yes"]);

    let sources = profile.json(&["article", "show", &id, "--sources"]);
    let sources = sources.as_array().unwrap();
    assert_eq!(sources.len(), 2);
    let source_id = sources
        .iter()
        .find(|row| row["feed_id"].as_i64() != feed.parse().ok())
        .unwrap()["id"]
        .as_i64()
        .unwrap()
        .to_string();
    assert_eq!(
        profile.json(&["article", "source", &source_id])["entry_id"].to_string(),
        source_id
    );
    let separated =
        profile.json(&["article", "source", &source_id, "--separate"])["article_id"].to_string();
    assert_ne!(id, separated);

    let plan = profile.json(&["article", "batch", "hide-read", &id, "--dry-run"]);
    assert_eq!(
        (plan["changed"].as_i64(), plan["undoable"].as_bool()),
        (Some(1), Some(true))
    );
    assert_eq!(profile.json(&["unread"])["unread"], 2);
    profile.json(&["article", "batch", "hide-read", &id]);
    let hidden = profile.json(&["article", "show", &id]);
    assert_eq!(hidden["hidden"], true);
    assert!(hidden["read_at"].is_string());
    assert_eq!(profile.json(&["article", "undo"])["changed"], 1);
    assert_eq!(profile.json(&["article", "redo"])["changed"], 1);
    profile.json(&["article", "hide", &id, "--off"]);
    profile.json(&["article", "acknowledge", &id]);
    profile.json(&["article", "unread", &id]);
    check(
        profile.out("json", &["article", "delete", &separated]),
        2,
        "requires --yes",
    );
    assert_eq!(
        profile.json(&["article", "delete", &separated, "--forget", "--yes"])["deleted"],
        1
    );
    assert_eq!(profile.json(&["unread"])["unread"], 1);
    assert!(profile.json(&["rule", "list"]).is_array());
    assert!(profile.json(&["rule", "test", "--article", &id]).is_array());
    check(profile.out("json", &["rule", "apply"]), 2, "requires --yes");
    assert!(profile.json(&["rule", "apply", "--article", &id])["changed"].is_number());

    let opml = dir.join("safe export 🐣.opml");
    let raw = check(profile.out("json", &["export"]), 0, "");
    assert!(utf8(&raw.stdout).contains("折り紙"));
    check(profile.out("json", &["export", path(&opml)]), 0, "");
    let bytes = fs::read(&opml).unwrap();
    assert_eq!(utf8(&bytes).trim_end(), utf8(&raw.stdout).trim_end());
    let error = profile.out("json", &["export", path(&opml)]);
    assert_eq!(error.status.code(), Some(1));
    assert!(error.stdout.is_empty() && !error.stderr.is_empty());
    assert_eq!(fs::read(&opml).unwrap(), bytes);
    assert_eq!(
        profile.json(&["import", path(&opml), "--dry-run"])["duplicates"],
        2
    );
    let backup = profile.json(&["backup", "create"])["backup"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        profile.json(&["backup", "list"]),
        serde_json::json!([backup])
    );
    check(
        profile.out("json", &["backup", "restore", &backup]),
        2,
        "specify --yes",
    );
    let target = Profile::new();
    assert_eq!(
        target.json(&["backup", "restore", &backup, "--yes"])["restored"],
        true
    );
    assert_eq!(target.json(&["database", "check"])["integrity"], "ok");
    assert!(target.json(&["database", "stats"]).is_object());
    assert_eq!(target.json(&["database", "optimize"])["optimized"], true);
    assert_eq!(
        target.json(&["database", "rebuild-search"])["rebuilt"],
        true
    );
    assert_eq!(target.json(&["database", "resume"])["writable"], true);
}

#[test]
fn exit_codes_are_typed_from_real_isolated_failures() {
    let p = Profile::new();
    let db = p.data.join("perch.db");
    check(
        p.out("json", &["tui"]),
        2,
        "requires an interactive terminal",
    );
    check(p.out("json", &["search", "("]), 2, "expected");
    check(
        p.out("json", &["update", "--all", "--feed", "1"]),
        2,
        "cannot be used",
    );
    p.config("[misspelled_section]\nno_such_key=true\n");
    let invalid = check(p.out("json", &["config", "validate"]), 3, "unknown");
    assert!(invalid.stdout.is_empty() && !db.exists());
    p.config("[general]\noffline = true\n[network.proxy]\nmode = \"off\"\n");
    check(p.out("json", &["update", "--all"]), 5, "Offline mode");
    check(p.out("json", &["job", "start", "integrity"]), 8, "running");
    let dry = check(
        p.out(
            "json",
            &[
                "--read-only",
                "feed",
                "add",
                "https://phase5.invalid/never",
                "--offline",
            ],
        ),
        2,
        "read-only",
    );
    assert!(dry.stdout.is_empty());
    fs::create_dir_all(&p.data).unwrap();
    fs::write(&db, b"synthetic invalid SQLite header").unwrap();
    let corrupt = p.out("json", &["database", "check"]);
    assert_eq!(corrupt.status.code(), Some(4));
    assert!(corrupt.stdout.is_empty() && !corrupt.stderr.is_empty());
    assert_eq!(fs::read(db).unwrap(), b"synthetic invalid SQLite header");

    let p = Profile::new();
    p.config("[network.proxy]\nmode = \"off\"\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/unauthorized", listener.local_addr().unwrap());
    let responder = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok((mut stream, _)) = listener.accept() {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut line = Vec::new();
                let mut byte = [0u8; 1];
                while line.len() < 16384 && stream.read_exact(&mut byte).is_ok() {
                    line.push(byte[0]);
                    if line.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                assert!(line.starts_with(b"GET /unauthorized "));
                stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                break;
            }
            assert!(Instant::now() < deadline, "no loopback request");
            thread::sleep(Duration::from_millis(10));
        }
    });
    let auth = check(p.out("json", &["feed", "add", &url]), 6, "401");
    assert!(auth.stdout.is_empty());
    responder.join().unwrap();
    let opml = p.root.path().join("mixed.opml");
    fs::write(&opml, r#"<opml version="2.0"><head><title>Mixed</title></head><body><outline text="Good" xmlUrl="https://phase5.invalid/valid"/><outline text="Invalid" xmlUrl="file:///missing"/></body></opml>"#).unwrap();
    let partial = parsed(&check(p.out("json", &["import", path(&opml)]), 7, ""));
    assert_eq!(partial["added"], 1);
    assert_eq!(partial["skipped"], 1);
    assert_eq!(p.json(&["feed", "list"]).as_array().unwrap().len(), 1);

    let lease = perch_platform::ProfileLock::try_acquire(&p.data)
        .unwrap()
        .unwrap();
    let locked = check(
        p.out(
            "json",
            &["feed", "add", "https://phase5.invalid/locked", "--offline"],
        ),
        8,
        "No direct database write was made",
    );
    assert!(locked.stdout.is_empty());
    drop(lease);
    assert_eq!(p.json(&["feed", "list"]).as_array().unwrap().len(), 1);
}
