//! Real binaries sharing one *isolated* profile. Neither an inherited console
//! nor an interactive desktop is required: POSIX PTY on Linux, ConPTY on Windows.
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use perch_app::wire::{Reply, Request};
use perch_platform::{ProfileLock, ipc};
use perch_storage::{Change, Entry, Feed, Store};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::Value;
use tempfile::TempDir;

#[path = "tui_ipc_flow/dwell.rs"]
mod dwell;

#[path = "support/resources.rs"]
mod process_resources;

// The screenshot can exercise the exact packed binary instead of the
// equivalent source rebuilt as part of Cargo's test graph.
const BIN: &str = match option_env!("PERCH_NATIVE_FIXTURE_BINARY") {
    Some(pinned) => pinned,
    None => env!("CARGO_BIN_EXE_perch"),
};
const ROWS: u16 = 45;
const COLS: u16 = 160;
const TIMEOUT: Duration = Duration::from_secs(12);
const POLL: Duration = Duration::from_millis(20);

struct Profile {
    root: TempDir,
    binary: PathBuf,
    benchmark_data: Option<PathBuf>,
    newest: String,
    older: String,
}

impl Profile {
    fn fixture() -> Self {
        Self::with_config(Some(
            "[general]\noffline = true\n[ui.datetime]\ntimezone = \"UTC\"\n",
        ))
    }

    // Fixtures testing independent mutations need a stable unread baseline
    // even on a heavily loaded machine. The dwell suite uses the real defaults.
    fn fixed_unread() -> Self {
        Self::with_config(Some(
            "[general]\noffline=true\n[ui.datetime]\ntimezone='UTC'\n[ui.articles]\nauto_mark_read=false\n",
        ))
    }

    fn with_config(settings: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let config = root.path().join("config");
        fs::create_dir(&config).unwrap();
        fs::create_dir(&data).unwrap();
        fs::create_dir(root.path().join("client")).unwrap();
        // No private credentials, desktop integrations, live subscriptions or
        // default profile files. All sample feeds are also paused individually.
        if let Some(settings) = settings {
            fs::write(config.join("config.toml"), settings).unwrap();
        }
        let store = Store::open(data.join("perch.db")).unwrap();
        let feeds = ["Field Notes", "Rust Journal", "Book Club", "Weekend Lab"]
            .iter()
            .enumerate()
            .map(|(i, title)| {
                store
                    .add_feed(&Feed {
                        title: title.to_string(),
                        url: format!("https://example.invalid/{i}/feed"),
                        folder: if i % 2 == 0 { "Reading" } else { "Development" }.into(),
                        paused: true,
                        pinned: i == 0,
                        ..Feed::default()
                    })
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let stories = [
            (
                "A walk through Kyoto",
                "<h2>Light on the river</h2><p>Before the city wakes, a heron waits beside the bridge.</p><blockquote>鴨川の朝。川面に冬の光が揺れる。</blockquote><p>The path winds past the stepping stones and a small bakery.</p><p><a href=\"https://example.invalid/notes\">Read the field notes</a></p>",
            ),
            (
                "Rust と日本語",
                "<p>文字幅と検索。小さな実験から始めよう。</p>",
            ),
            ("Books to read in winter", "A shelf of short stories."),
            ("Measuring terminal latency", "Timing the very first frame."),
            ("A pocket atlas of trees", "A weekend sketchbook."),
            (
                "Safer updates with SQLite",
                "An introduction to transactions.",
            ),
            ("海辺の図書館", "風の音とページをめくる音。"),
            ("Writing an Atom feed", "A compact format and a local test."),
        ];
        let ids = stories
            .iter()
            .enumerate()
            .map(|(i, (title, body))| {
                let at = 1_797_390_000_000 - i as i64 * 1_620_000;
                let entry = Entry {
                    title: title.to_string(),
                    body: body.to_string(),
                    published: Some(at - 60_000),
                    url: format!("https://example.invalid/stories/{i}"),
                    author: "Perch Journal".into(),
                    ..Entry::default()
                };
                store
                    .ingest(feeds[i % feeds.len()], &[entry], at)
                    .unwrap()
                    .new[0]
            })
            .collect::<Vec<_>>();
        store
            .change(&[ids[2], ids[5]], &Change::Star(true), 0)
            .unwrap();
        store.change(&[ids[3]], &Change::Later(true), 0).unwrap();
        Self {
            root,
            binary: PathBuf::from(BIN),
            benchmark_data: None,
            newest: ids[0].to_string(),
            older: ids[1].to_string(),
        }
    }

    fn data(&self) -> PathBuf {
        self.benchmark_data
            .clone()
            .unwrap_or_else(|| self.root.path().join("data"))
    }

    fn env(&self) -> Vec<(&'static str, PathBuf)> {
        let mut vars = vec![
            ("PERCH_CONFIG_DIR", self.root.path().join("config")),
            ("PERCH_DATA_DIR", self.data()),
            ("PERCH_PROFILE", "default".into()),
            ("TERM", "xterm-256color".into()),
            ("HOME", self.root.path().to_owned()),
            ("USERPROFILE", self.root.path().to_owned()),
            ("LOCALAPPDATA", self.root.path().to_owned()),
            ("LANG", "C.UTF-8".into()),
        ];
        // Explicitly preserve LLVM's per-process coverage destination so
        // the PTY/IPC children are counted without inheriting planner settings.
        for key in [
            "SystemRoot",
            "WINDIR",
            "PATH",
            "TEMP",
            "TMP",
            "LLVM_PROFILE_FILE",
        ] {
            if let Some(value) = std::env::var_os(key) {
                vars.push((key, value.into()));
            }
        }
        vars
    }

    fn cli(&self, args: &[&str], code: i32) -> Output {
        let out = Command::new(&self.binary)
            .env_clear()
            .envs(self.env())
            .current_dir(self.root.path().join("client"))
            .args(["--format", "json", "--non-interactive"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.cli(args, 0);
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {output:?} {e}"))
    }

    fn wait_available(&self) {
        let start = Instant::now();
        loop {
            if let Some(released) = ProfileLock::try_acquire(&self.data()).unwrap() {
                drop(released);
                return;
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "stopped reader did not release profile ownership"
            );
            thread::sleep(POLL);
        }
    }

    fn wait_read(&self, id: &str) {
        let start = Instant::now();
        loop {
            if self.json(&["article", "show", id])["read_at"].is_string() {
                break;
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "reader did not mark article {id} read"
            );
            thread::sleep(POLL);
        }
    }
}

// A real terminal replies to DSR both during ConPTY startup and when
// Crossterm re-establishes its cursor position after a POSIX window resize.
// Let the VT parser handle CSI sequences fragmented across multiple reads.
struct Input(Box<dyn Write + Send>);

impl Input {
    fn send(&mut self, keys: &str) {
        self.0.write_all(keys.as_bytes()).unwrap();
        self.0.flush().unwrap();
    }
}

impl vt100::Callbacks for Input {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if c == 'n' && i1.is_none() && i2.is_none() && params == [&[6]] {
            let (row, col) = screen.cursor_position();
            self.send(&format!("\x1b[{};{}R", row + 1, col + 1));
        }
    }
}

struct Reader {
    child: Box<dyn Child + Send + Sync>,
    terminal: Box<dyn MasterPty + Send>,
    frames: mpsc::Receiver<Vec<u8>>,
    parser: vt100::Parser<Input>,
    #[cfg(unix)]
    original_mode: String,
}

impl Reader {
    fn start(profile: &Profile, args: &[&str]) -> Self {
        Self::start_binary(profile, &profile.binary, args)
    }

    fn start_binary(profile: &Profile, binary: &Path, args: &[&str]) -> Self {
        Self::start_with(profile, binary, args, &[])
    }

    fn start_with(profile: &Profile, binary: &Path, args: &[&str], env: &[(&str, &Path)]) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                ..Default::default()
            })
            .unwrap();
        let mut command = CommandBuilder::new(binary);
        command.cwd(profile.root.path());
        command.env_clear();
        for (k, v) in profile.env() {
            command.env(k, v);
        }
        for (k, v) in env {
            command.env(k, v);
        }
        command.args(args);
        let mut output = pair.master.try_clone_reader().unwrap();
        let input = pair.master.take_writer().unwrap();
        #[cfg(unix)]
        let original_mode = format!("{:?}", pair.master.get_termios().expect("terminal mode"));
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let (tx, frames) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0; 8192];
            while let Ok(n) = output.read(&mut buffer) {
                if n == 0 || tx.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            terminal: pair.master,
            frames,
            parser: vt100::Parser::new_with_callbacks(
                std::num::NonZeroU16::new(ROWS).unwrap(),
                std::num::NonZeroU16::new(COLS).unwrap(),
                0,
                Input(input),
            ),
            #[cfg(unix)]
            original_mode,
        }
    }

    fn process(&mut self) {
        if let Ok(bytes) = self.frames.recv_timeout(POLL) {
            self.parser.process(&bytes);
        }
        for bytes in self.frames.try_iter().take(64) {
            self.parser.process(&bytes);
        }
    }

    fn expect(&mut self, text: &str) {
        self.wait_screen(text, |screen| screen.contains(text));
    }

    fn wait_screen(&mut self, label: &str, predicate: impl Fn(&str) -> bool) {
        let start = Instant::now();
        loop {
            self.process();
            let screen = self.parser.screen().contents();
            if predicate(&screen) {
                break;
            }
            let status = self.child.try_wait().unwrap();
            assert!(
                status.is_none() && start.elapsed() < TIMEOUT,
                "expected {label:?}, status {status:?}, got:\n{screen}"
            );
        }
    }

    fn expect_rank(&mut self, index: usize, count: usize) {
        let rank = format!("{index}/{count}");
        self.wait_screen(&rank, |screen| {
            screen
                .split(|c: char| !(c.is_ascii_digit() || c == '/'))
                .any(|part| part == rank)
        });
    }

    fn send(&mut self, keys: &str) {
        self.parser.callbacks_mut().send(keys);
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        self.parser.screen_mut().set_size(
            std::num::NonZeroU16::new(rows).unwrap(),
            std::num::NonZeroU16::new(cols).unwrap(),
        );
        self.terminal
            .resize(PtySize {
                rows,
                cols,
                ..PtySize::default()
            })
            .unwrap();
    }

    fn wait_exit(&mut self, code: u32) {
        let start = Instant::now();
        let status = loop {
            self.process();
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "reader failed to exit:\n{}",
                self.parser.screen().contents()
            );
        };
        assert_eq!(
            status.exit_code(),
            code,
            "{}",
            self.parser.screen().contents()
        );
    }

    fn quit(mut self) {
        self.send("qy");
        self.wait_exit(0);
        // ConPTY may deliver its final screen restoration after process exit.
        let start = Instant::now();
        loop {
            self.process();
            let screen = self.parser.screen();
            if !screen.alternate_screen()
                && !screen.hide_cursor()
                && screen.mouse_protocol_mode() == vt100::MouseProtocolMode::None
            {
                break;
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "terminal not restored:\n{}",
                screen.contents()
            );
        }
        assert_eq!(self.terminal.get_size().unwrap().rows, ROWS);
        #[cfg(unix)]
        assert_eq!(
            format!("{:?}", self.terminal.get_termios().expect("terminal mode")),
            self.original_mode
        );
    }

    fn capture(&self) {
        // Explicit opt-in, limited to synthetic documentation fixtures.
        if std::env::var_os("PERCH_CAPTURE_TEST_SCREENS").is_none_or(|s| s != "1") {
            return;
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tools");
        fs::create_dir_all(&dir).unwrap();
        let screen = self.parser.screen();
        fs::write(
            dir.join("perch-screen.txt"),
            screen.rows(0, COLS).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        fs::write(dir.join("perch-screen.ansi"), screen.contents_formatted()).unwrap();
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // A failed assertion must not leave a running reader or held lock.
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn real_reader_forwards_cli_changes_and_restores_terminal() {
    let profile = Profile::fixture();
    let mut reader = Reader::start(&profile, &[]);
    reader.expect("Light on the river");
    reader.expect("Rust と日本語");
    reader.expect("All Unread");
    reader.expect("Read the field notes");
    let screen = reader.parser.screen().contents();
    for folder in ["Development", "Reading"] {
        assert_eq!(screen.matches(folder).count(), 1, "{screen}");
    }
    reader.capture();
    assert!(ProfileLock::try_acquire(&profile.data()).unwrap().is_none());
    // A second real reader and a maintenance CLI cannot seize ownership.
    Reader::start(&profile, &["tui"]).wait_exit(8);
    profile.cli(&["database", "rebuild-search"], 8);
    assert_eq!(profile.json(&["unread"])["unread"], 8);

    reader.send("j");
    reader.expect("文字幅と検索");
    assert_eq!(
        profile.json(&["unread"])["unread"],
        8,
        "navigation must not mark read"
    );
    reader.send("\r");
    profile.wait_read(&profile.older);
    assert_eq!(profile.json(&["unread"])["unread"], 7);
    reader.send("q");
    reader.expect("All Unread");

    // A star requested by an independent CLI is observable through the running TUI.
    profile.cli(&["article", "star", &profile.newest], 0);
    reader.send("gs");
    reader.expect("Light on the river");
    assert_eq!(
        profile.json(&["article", "show", &profile.newest])["starred"],
        true
    );
    profile.cli(&["article", "undo"], 0);
    assert_eq!(
        profile.json(&["article", "show", &profile.newest])["starred"],
        false
    );
    profile.cli(&["article", "redo"], 0);
    let output = profile.root.path().join("client/copy.opml");
    profile.cli(&["export", "copy.opml"], 0);
    assert!(
        output.is_file(),
        "IPC must resolve relative paths in the client's cwd"
    );
    assert!(!profile.root.path().join("copy.opml").exists());
    reader.quit();

    // Restart the executable outside IPC and verify the durable result.
    assert!(ProfileLock::try_acquire(&profile.data()).unwrap().is_some());
    assert_eq!(
        profile.json(&["article", "show", &profile.newest])["starred"],
        true
    );
    assert_eq!(profile.json(&["unread"])["unread"], 7);
}

#[test]
fn visible_row_edits_survive_resize_and_filter_without_losing_selection() {
    let profile = Profile::fixed_unread();
    let mut reader = Reader::start(&profile, &[]);
    reader.expect("Light on the river");
    reader.send("j");
    reader.expect("文字幅と検索");
    // Mark the *preceding* article read from another process. All Unread is
    // a snapshot: do not remove its first row or move the live cursor.
    profile.cli(&["article", "read", &profile.newest], 0);
    profile.cli(&["article", "star", &profile.older], 0);
    reader.expect("7 unread");
    reader.expect(">●★");
    // VT wrap flags may join entire lines in `contents()`; inspect physical rows.
    let rows = reader.parser.screen().rows(0, COLS).collect::<Vec<_>>();
    assert!(rows[0].contains("2/8"), "{rows:?}");
    assert!(rows[1].contains("A walk through Kyoto"), "{rows:?}");
    assert!(
        rows[2].contains(">●★") && rows[2].contains("Rust と日本語"),
        "{rows:?}"
    );
    assert!(rows.iter().any(|r| r.contains("文字幅と検索")), "{rows:?}");

    reader.resize(10, 40);
    reader.expect("Rust と日本語");
    reader.send("/feed:rust\r");
    reader.expect("1/2");
    let compact = reader.parser.screen().contents();
    assert!(!compact.contains("A walk through Kyoto"), "{compact}");
    reader.resize(ROWS, COLS);
    reader.expect("文字幅と検索");
    reader.expect("Safer updates with SQLite");
    assert_eq!(profile.json(&["unread"])["unread"], 7);
    reader.send("\r");
    profile.wait_read(&profile.older);
    reader.send("q");
    reader.expect("All Unread");
    reader.quit();
    assert_eq!(profile.json(&["unread"])["unread"], 6);
}

#[test]
fn bulk_shortcuts_distinguish_frozen_age_list_feed_and_global_scopes() {
    let profile = Profile::fixed_unread();
    let mut reader = Reader::start(&profile, &[]);
    reader.expect_rank(1, 8);
    reader.send("j");
    reader.expect_rank(2, 8);
    let (selected, changed, _) = next_bulk_preview(&mut reader, "ao");
    assert_eq!((selected, changed), (6, 6));
    reader.send("\x03");
    reader.wait_screen("cancelled preview", |screen| !screen.contains("[y/N]"));
    assert_unread_live(&profile, 8);

    assert_eq!(apply_bench_bulk(&mut reader, "ao"), (6, 6));
    assert_unread_live(&profile, 2);
    assert!(profile.json(&["article", "show", &profile.older])["read_at"].is_null());
    assert!(profile.json(&["article", "show", &profile.newest])["read_at"].is_null());
    // au changes the manual override on the already-unread pair as well.
    assert_eq!(apply_bench_bulk(&mut reader, "au"), (8, 8));
    assert_unread_live(&profile, 8);
    assert_eq!(apply_bench_bulk(&mut reader, "af"), (2, 2));
    assert_unread_live(&profile, 6);
    assert!(profile.json(&["article", "show", &profile.older])["read_at"].is_string());
    assert!(profile.json(&["article", "show", &profile.newest])["read_at"].is_null());
    assert_eq!(apply_bench_bulk(&mut reader, "aA"), (6, 6));
    assert_unread_live(&profile, 0);
    reader.quit();
}

#[test]
fn frozen_unseen_pages_exclude_new_arrivals_from_bulk_until_rebuilt() {
    let profile = Profile::fixture();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let local = format!("http://{}/feed", socket.local_addr().unwrap());
    fs::write(
        profile.root.path().join("config/config.toml"),
        "[general]\noffline=false\nremember_ui=false\n[refresh]\nstartup=false\n[network.proxy]\nmode='off'\n[ui.articles]\nauto_mark_read=false\n",
    )
    .unwrap();

    // Seed beyond the in-memory page size before launching any real process.
    let store = Store::open(profile.data().join("perch.db")).unwrap();
    let deep = store
        .add_feed(&Feed {
            url: local,
            title: "Archive Journal".into(),
            paused: true,
            ..Feed::default()
        })
        .unwrap();
    let mirror = store
        .add_feed(&Feed {
            url: "https://example.invalid/mirror".into(),
            title: "Archive Mirror".into(),
            paused: true,
            ..Feed::default()
        })
        .unwrap();
    let backlog: Vec<_> = (0..120)
        .map(|i| Entry {
            external_id: Some(format!("deep-{i}")),
            url: format!("https://example.invalid/deep/{i}"),
            // Sort below "A pocket atlas of trees" even before the revision.
            title: format!("{i:03} Archive story"),
            published: Some(1_690_000_000_000 + i * 1000),
            body: "An article that used to be on an unopened page.".into(),
            ..Entry::default()
        })
        .collect();
    let ids = store.ingest(deep, &backlog, 1_690_001_000_000).unwrap().new;
    let syndicated = Entry {
        title: "Alternate archive edition".into(),
        ..backlog[1].clone()
    };
    store
        .ingest(mirror, &[syndicated], 1_690_001_001_000)
        .unwrap();
    let deliveries = store.entries(ids[1]).unwrap();
    let original = deliveries.iter().find(|e| e.feed_id == deep).unwrap();
    let alternate = deliveries.iter().find(|e| e.feed_id == mirror).unwrap();
    store.choose_source(original.id).unwrap();
    let alt_id = alternate.id.to_string();
    // The revision must target the last row of the original descending title snapshot.
    let order = store
        .query_ids(
            &perch_storage::SearchOptions {
                sort: "title".into(),
                unread: true,
                ..Default::default()
            },
            Default::default(),
        )
        .unwrap();
    assert_eq!(order.last(), Some(&ids[0]));
    drop(store);

    let mut reader = Reader::start(&profile, &[]);
    reader.expect("1/128");
    reader.send("st");
    reader.expect("風の音とページ");
    reader.expect_rank(1, 128);
    // Neither row was loaded into the renderer before these CLI processes.
    let oldest = ids[0].to_string();
    profile.cli(&["article", "read", &oldest], 0);
    profile.cli(&["article", "source", &alt_id], 0);

    socket.set_nonblocking(true).unwrap();
    let responder = thread::spawn(move || {
        let start = Instant::now();
        let mut stream = loop {
            match socket.accept() {
                Ok((stream, _)) => break stream,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && start.elapsed() < TIMEOUT =>
                {
                    thread::sleep(POLL);
                }
                Err(e) => panic!("Mock feed did not receive a request: {e}"),
            }
        };
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut buffer = Vec::new();
        let mut part = [0; 2048];
        while !buffer.windows(4).any(|x| x == b"\r\n\r\n") && buffer.len() < 8192 {
            let n = stream.read(&mut part).unwrap();
            assert!(n > 0);
            buffer.extend_from_slice(&part[..n]);
        }
        let xml = r#"<rss version="2.0"><channel><title>Archive Journal</title>
          <link>https://example.invalid/archive</link><description>Isolated test only.</description>
          <item><title>Zzz revised bottom story</title><guid isPermaLink="false">deep-0</guid>
          <link>https://example.invalid/deep/0</link><pubDate>Fri, 02 Dec 2022 00:00:00 GMT</pubDate></item>
          <item><title>Zzz fresh arrival</title><guid isPermaLink="false">new-arrival</guid>
          <link>https://example.invalid/new</link></item></channel></rss>"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}", xml.len()).unwrap();
    });
    let update = profile.json(&["update", "--feed", &deep.to_string(), "--force"]);
    responder.join().unwrap();
    assert_eq!(update[0]["added"], 1, "{update}");
    assert_eq!(update[0]["updated"], 1, "{update}");
    reader.expect("New data");
    reader.send("G");
    reader.expect("128/128");
    reader.expect("Zzz revised bottom story");
    assert!(
        !reader
            .parser
            .screen()
            .contents()
            .contains("Zzz fresh arrival")
    );
    reader.send("gg");
    reader.expect("1/128");
    reader.send("aa");
    reader.expect("128 selected");
    reader.send("ar");
    reader.expect("[y/N]");
    reader.send("n");
    reader.wait_screen("dismissed bulk preview", |screen| !screen.contains("[y/N]"));
    assert_eq!(profile.json(&["unread"])["unread"], 128);
    reader.send("ar");
    reader.expect("[y/N]");
    reader.send("y");
    reader.expect("1 unread");

    // Reload creates a new view; the retained unseen arrival is a member now.
    reader.send("R");
    reader.expect_rank(1, 1);
    reader.expect("Zzz fresh arrival");
    reader.send("aA");
    reader.expect("[y/N]");
    reader.send("y");
    reader.expect("0 unread");
    reader.quit();
    assert_eq!(profile.json(&["unread"])["unread"], 0);
}

#[test]
fn recovery_rejects_forwarded_edits_until_valid_configuration_is_loaded() {
    let profile = Profile::fixture();
    let path = profile.root.path().join("config/config.toml");
    let valid = fs::read(&path).unwrap();
    fs::write(&path, "[general]\noffline=true\nnonexistent_flag=true\n").unwrap();
    let mut reader = Reader::start(&profile, &[]);
    reader.expect("Recovery");
    profile.cli(&["article", "read", &profile.newest], 3);
    assert_eq!(profile.json(&["unread"])["unread"], 8);

    fs::write(&path, valid).unwrap();
    reader.expect("Settings reloaded");
    profile.cli(&["article", "read", &profile.newest], 0);
    reader.expect("7 unread");
    reader.quit();
    assert_eq!(profile.json(&["unread"])["unread"], 7);
}

#[test]
fn staged_reload_is_not_active_for_either_cli_observer() {
    let profile = Profile::fixture();
    let config = profile.root.path().join("config/config.toml");
    let marker = profile.data().join("perch.db.restore-in-progress");
    let put_interval = |interval: &str| {
        fs::write(
            &config,
            format!("[general]\noffline=true\n[refresh]\ninterval={interval:?}\n"),
        )
        .unwrap();
    };
    let interval = |args: &[&str]| {
        let output = profile.cli(args, 0);
        let contents = String::from_utf8(output.stdout).unwrap();
        let parsed: toml::Value = toml::from_str(&contents).unwrap();
        parsed["refresh"]["interval"].as_str().unwrap().to_owned()
    };
    put_interval("15m");
    let mut reader = Reader::start(&profile, &["tui"]);
    reader.expect("Light on the river");
    assert!(ProfileLock::is_owned(&profile.data()).unwrap());
    let generation = profile.json(&["doctor"])["configuration_generation"]
        .as_u64()
        .unwrap();
    assert_eq!(interval(&["config", "show", "--effective"]), "15m");

    fs::write(&marker, b"test").unwrap();
    put_interval("27m");
    let started = Instant::now();
    loop {
        reader.process();
        let doctor = profile.json(&["doctor"]);
        if doctor["configuration_pending"] == true && doctor["configuration_error"].is_string() {
            assert_eq!(doctor["configuration_generation"], generation);
            break;
        }
        assert!(
            started.elapsed() < TIMEOUT,
            "candidate not staged: {doctor:?}"
        );
        thread::sleep(POLL);
    }
    assert_eq!(interval(&["config", "show", "--effective"]), "15m");
    assert_eq!(
        interval(&["--read-only", "config", "show", "--effective"]),
        "15m"
    );
    let diff = profile.cli(&["config", "show", "--diff"], 0).stdout;
    assert!(!String::from_utf8(diff).unwrap().contains("27m"));

    fs::remove_file(&marker).unwrap();
    let started = Instant::now();
    loop {
        reader.process();
        let doctor = profile.json(&["doctor"]);
        if doctor["configuration_generation"] == generation + 1 {
            assert_eq!(doctor["configuration_pending"], false);
            assert!(doctor["configuration_error"].is_null());
            break;
        }
        assert!(
            started.elapsed() < TIMEOUT,
            "candidate not retried: {doctor:?}"
        );
        thread::sleep(POLL);
    }
    assert_eq!(interval(&["config", "show", "--effective"]), "27m");
    reader.quit();
    assert!(!ProfileLock::is_owned(&profile.data()).unwrap());

    // A held, nonresponsive owner must not silently return the candidate.
    let lease = ProfileLock::try_acquire(&profile.data()).unwrap().unwrap();
    put_interval("41m");
    profile.cli(&["config", "show", "--effective"], 8);
    drop(lease);
    assert_eq!(interval(&["config", "show", "--effective"]), "41m");
}

#[test]
fn read_only_owner_and_incompatible_protocol_never_write() {
    let profile = Profile::fixture();
    let mut reader = Reader::start(&profile, &["--read-only", "tui"]);
    reader.expect("Light on the river");
    profile.cli(&["article", "read", &profile.newest], 2);
    let mut request = Request::command(
        102,
        vec!["article".into(), "read".into(), profile.newest.clone()],
    );
    request.version += 1;
    let raw = ipc::request(&profile.data(), &serde_json::to_string(&request).unwrap()).unwrap();
    let reply: Reply = serde_json::from_str(&raw).unwrap();
    assert_eq!(reply.result.code, 8);
    assert!(!reply.matches(&request));
    reader.quit();
    assert_eq!(profile.json(&["unread"])["unread"], 8);
}

#[test]
fn interrupted_reader_releases_lock_and_committed_state_survives() {
    let profile = Profile::fixture();
    let mut reader = Reader::start(&profile, &["tui"]);
    reader.expect("Light on the river");
    profile.cli(&["article", "read", &profile.newest], 0);
    reader.child.kill().unwrap();
    let _ = reader.child.wait().unwrap();
    drop(reader);
    // Windows may signal the observed process exit a little before all pipe
    // and file handles are closed. Wait for ownership, rather than retry a write.
    profile.wait_available();
    profile.cli(&["database", "check"], 0);
    assert_eq!(profile.json(&["unread"])["unread"], 7);
    // A held lock without a serving reader must not allow CLI fallback.
    let lease = ProfileLock::try_acquire(&profile.data())
        .unwrap()
        .expect("profile owner");
    profile.cli(&["article", "read", &profile.older], 8);
    drop(lease);
    assert_eq!(profile.json(&["unread"])["unread"], 7);
}

fn child_rss_kib(pid: u32) -> Option<u64> {
    child_memory_kib(pid, false)
}

fn child_memory_kib(pid: u32, peak: bool) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let body = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        body.lines().find_map(|line| {
            line.strip_prefix(if peak { "VmHWM:" } else { "VmRSS:" })?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
    }
    #[cfg(windows)]
    {
        let name = if peak {
            "PeakWorkingSet64"
        } else {
            "WorkingSet64"
        };
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("(Get-Process -Id {pid}).{name}"))
            .output()
            .ok()?;
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<u64>()
            .ok()
            .map(|n| n / 1024)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (pid, peak);
        None
    }
}

#[test]
#[ignore = "requires an explicitly opted-in marked synthetic fixture and a built release executable"]
fn release_interaction_cost_on_large_fixture() {
    let path = PathBuf::from(std::env::var_os("PERCH_TUI_BENCH").unwrap());
    let data = path.parent().unwrap();
    assert_eq!(path.file_name().unwrap(), "perch.db");
    assert!(
        data.join("PERCH-SYNTHETIC").is_file(),
        "use only an isolated synthetic fixture"
    );
    let binary = PathBuf::from(std::env::var_os("PERCH_TUI_RELEASE").unwrap());
    let db = Store::reader(&path).unwrap();
    let articles = db.stats().unwrap().articles as usize;
    let unread = db.unread().unwrap() as usize;
    assert!(articles >= 300000 && unread >= 100);
    drop(db);

    let mut profile = Profile::fixture();
    profile.benchmark_data = Some(data.to_path_buf());
    fs::write(
        profile.root.path().join("config/config.toml"),
        "[general]\noffline=true\nremember_ui=false\n[ui.datetime]\ntimezone='UTC'\n",
    )
    .unwrap();

    let mut times: [Vec<f64>; 9] = Default::default();
    for run in 0..=20 {
        let start = Instant::now();
        let mut reader = Reader::start_binary(&profile, &binary, &["--read-only"]);
        wait_frame(
            &mut reader,
            "first populated unread frame",
            |header, row, _| {
                scoped_header(header, "All Unread", "1/") && selected_headline(row).is_some()
            },
        );
        let head = Instant::now();
        reader.expect_rank(1, unread);
        let settled = Instant::now();
        reader.send("\x1b[6~");
        let suffix = format!("/{unread}");
        reader.wait_screen("next page", |screen| {
            screen
                .split(|c: char| !(c.is_ascii_digit() || c == '/'))
                .any(|part| {
                    part.strip_suffix(&suffix)
                        .and_then(|n| n.parse::<usize>().ok())
                        .is_some_and(|n| n > 1 && n < unread)
                })
        });
        let next = Instant::now();

        reader.send("G");
        reader.expect_rank(unread, unread);
        let tail = Instant::now();
        reader.send("gg");
        reader.expect_rank(1, unread);
        let first = Instant::now();

        reader.send("\x1b[F");
        reader.expect_rank(unread, unread);
        let end = Instant::now();
        let selected = format!("{unread} selected");
        reader.send("\x01");
        reader.expect(&selected);
        let select = Instant::now();
        reader.send("\x1b");
        reader.wait_screen("clear selection", |screen| !screen.contains(&selected));
        let clear = Instant::now();
        reader.send("aa");
        reader.expect(&selected);
        let alias = Instant::now();
        reader.quit();
        if run == 0 {
            println!(
                "First launch (OS cache not flushed): populated {:.3}ms; total ready {:.3}ms",
                (head - start).as_secs_f64() * 1000.0,
                (settled - start).as_secs_f64() * 1000.0
            );
        } else {
            for (vec, duration) in times.iter_mut().zip([
                head - start,
                settled - start,
                next - settled,
                tail - next,
                first - tail,
                end - first,
                select - end,
                clear - select,
                alias - clear,
            ]) {
                vec.push(duration.as_secs_f64() * 1000.0);
            }
        }
    }
    println!("Database rows: {articles}, unread: {unread}");
    for (row, samples) in [
        "launch populated",
        "launch total ready",
        "PageDown",
        "G",
        "gg",
        "End",
        "Ctrl+A",
        "Esc",
        "aa",
    ]
    .into_iter()
    .zip(&mut times)
    {
        samples.sort_by(f64::total_cmp);
        println!(
            "{row}: n={} p50={:.3}ms p95={:.3}ms max={:.3}ms",
            samples.len(),
            samples[9],
            samples[18],
            samples[19]
        );
    }

    let mut reader = Reader::start_binary(&profile, &binary, &["--read-only"]);
    reader.expect_rank(1, unread);
    let rss_before = reader.child.process_id().and_then(child_rss_kib);
    let start = Instant::now();
    reader.send("ga");
    wait_frame(
        &mut reader,
        "first populated All Articles frame",
        |header, row, _| {
            scoped_header(header, "All Articles", "1/") && selected_headline(row).is_some()
        },
    );
    let all_prefix = start.elapsed();
    reader.expect_rank(1, articles);
    let all = start.elapsed();
    let start = Instant::now();
    reader.send("G");
    reader.expect_rank(articles, articles);
    let tail = start.elapsed();
    let start = Instant::now();
    reader.send("aa");
    reader.expect(&format!("{articles} selected"));
    let select = start.elapsed();
    let rss_after = reader.child.process_id().and_then(child_rss_kib);
    println!(
        "Full view n=1: first populated={all_prefix:?} total ready={all:?} G={tail:?} aa={select:?}, RSS KiB {rss_before:?}->{rss_after:?}"
    );
    reader.quit();
}

fn next_bulk_preview(reader: &mut Reader, keys: &str) -> (usize, usize, Duration) {
    reader.wait_screen("previous operation toast gone", |s| {
        !s.contains("Changed ") && !s.contains("Bulk cancellation requested")
    });
    let start = Instant::now();
    reader.send(keys);
    reader.expect("[y/N]");
    let duration = start.elapsed();
    let row = reader
        .parser
        .screen()
        .rows(0, COLS)
        .find(|line| line.contains("would change") && line.contains("[y/N]"))
        .expect("the preview must disclose selection and changed counts");
    let mut numbers = row
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|word| word.parse::<usize>().ok());
    (numbers.next().unwrap(), numbers.next().unwrap(), duration)
}

fn dismiss_bulk_preview(reader: &mut Reader) {
    reader.send("n");
    reader.wait_screen("dismissed preview", |s| !s.contains("[y/N]"));
}

fn apply_bench_bulk(reader: &mut Reader, mode: &str) -> (usize, usize) {
    let (selected, changed, preview) = next_bulk_preview(reader, mode);
    let start = Instant::now();
    reader.send("y");
    reader.expect(&format!("Changed {changed} articles"));
    println!(
        "{mode} n=1: selected={selected}, would change={changed}; preview={preview:?} confirm-to-toast={:?}",
        start.elapsed()
    );
    (selected, changed)
}

fn rebuild_large_unread(reader: &mut Reader, unread: usize, starred: usize) {
    // Both group changes render different headers, so a previous rank cannot
    // satisfy the wait while the worker is still materializing a view.
    reader.send("gs");
    reader.wait_screen("Starred header", |s| {
        s.lines()
            .next()
            .is_some_and(|h| h.contains("Starred") && h.contains('▸'))
    });
    // The scope name can change before its first committed page arrives.
    reader.expect_rank(usize::from(starred > 0), starred);
    reader.send("gu");
    reader.wait_screen("All Unread header", |s| {
        s.lines()
            .next()
            .is_some_and(|h| h.contains("All Unread") && h.contains('▸'))
    });
    reader.expect_rank(1, unread);
}

fn assert_unread_live(profile: &Profile, expected: usize) {
    let start = Instant::now();
    loop {
        if profile.json(&["unread"])["unread"].as_u64() == Some(expected as u64) {
            return;
        }
        assert!(
            start.elapsed() < TIMEOUT,
            "expected {expected} unread after committed operation"
        );
        thread::sleep(POLL);
    }
}

#[test]
#[ignore = "requires a separately marked disposable 1M-item clone and a release executable; modifies that clone"]
fn release_mutable_interaction_cost_on_large_fixture() {
    let supplied = PathBuf::from(std::env::var_os("PERCH_TUI_MUTATION_BENCH").unwrap());
    assert!(
        supplied.is_absolute(),
        "require an absolute disposable path"
    );
    let path = supplied.canonicalize().unwrap();
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()
        .unwrap();
    let data = path.parent().unwrap();
    assert!(data.starts_with(base));
    let clone_name = data.file_name().unwrap().to_string_lossy();
    assert!(
        clone_name.starts_with("phase2-mutable-pty-")
            || clone_name.starts_with("phase3-preview-pty-")
    );
    assert!(
        data.join("PERCH-MUTABLE-TUI-BENCH").is_file(),
        "never modify the source fixture"
    );
    assert!(
        !data.join("PERCH-SYNTHETIC").exists(),
        "source fixture marker must not be carried over"
    );
    assert_eq!(path.file_name().unwrap(), "perch.db");

    let binary = PathBuf::from(std::env::var_os("PERCH_TUI_RELEASE").unwrap())
        .canonicalize()
        .unwrap();
    let db = Store::reader(&path).unwrap();
    let initial = db.unread().unwrap() as usize;
    assert_eq!(db.stats().unwrap().articles, 1_000_000);
    assert_eq!(initial, 100_000);
    let starred = db
        .query_count(&perch_storage::SearchOptions {
            search: "is:starred".into(),
            ..Default::default()
        })
        .unwrap();
    assert_ne!(
        starred, initial,
        "distinct totals synchronize the real page transition"
    );
    drop(db);

    let mut profile = Profile::fixture();
    profile.benchmark_data = Some(data.to_path_buf());
    fs::write(
        profile.root.path().join("config/config.toml"),
        "[general]\noffline=true\nremember_ui=false\n[storage]\nretention='unlimited'\n[ui.articles]\nauto_mark_read=false\n",
    )
    .unwrap();
    let mut reader = Reader::start_binary(&profile, &binary, &[]);
    reader.expect_rank(1, initial);

    let start = Instant::now();
    reader.send("ar");
    reader.expect("Preparing bulk operation");
    reader.send("\x03");
    reader.expect("Bulk cancellation requested");
    println!(
        "ar cancel in planning n=1: request-to-visible={:?}",
        start.elapsed()
    );
    assert_unread_live(&profile, initial);

    let (selected, changed, dur) = next_bulk_preview(&mut reader, "ar");
    assert_eq!((selected, changed), (initial, initial));
    assert!(dur < TIMEOUT);
    // Confirm then cancel while the commit is being prepared. The next preview
    // drains behind this job on the real backend worker, so it also verifies
    // the cancellation did not race a delayed database mutation.
    let start = Instant::now();
    reader.send("y");
    reader.expect("Preparing bulk operation");
    reader.send("\x03");
    // The backend's definitive cancellation can replace the transient toast
    // in the same frame. Verify settlement and the unchanged next preview.
    reader.wait_screen("native commit is no longer active", |screen| {
        !screen.contains("Preparing bulk operation") && !screen.contains("[y/N]")
    });
    println!(
        "ar cancel in write n=1: request-to-settled-frame={:?}",
        start.elapsed()
    );
    let (selected, changed, _) = next_bulk_preview(&mut reader, "ar");
    assert_eq!((selected, changed), (initial, initial));
    dismiss_bulk_preview(&mut reader);
    assert_unread_live(&profile, initial);

    assert_eq!(apply_bench_bulk(&mut reader, "ar"), (initial, initial));
    assert_unread_live(&profile, 0);
    // ar did not rebuild. au uses the same previous 100k members.
    assert_eq!(apply_bench_bulk(&mut reader, "au"), (initial, initial));
    assert_unread_live(&profile, initial);

    let start = Instant::now();
    reader.send("u");
    assert_unread_live(&profile, 0);
    println!(
        "Undo au n=1: key-to-verified CLI unread={:?}",
        start.elapsed()
    );
    let start = Instant::now();
    reader.send("\x12");
    assert_unread_live(&profile, initial);
    println!(
        "Redo au n=1: key-to-verified CLI unread={:?}",
        start.elapsed()
    );
    rebuild_large_unread(&mut reader, initial, starred);

    let (selected, changed) = apply_bench_bulk(&mut reader, "ao");
    assert!(changed > 0 && changed <= selected && selected < initial);
    assert_unread_live(&profile, initial - changed);
    reader.send("u");
    assert_unread_live(&profile, initial);
    rebuild_large_unread(&mut reader, initial, starred);

    let (selected, changed) = apply_bench_bulk(&mut reader, "af");
    assert!(changed > 0 && changed <= selected && selected < initial);
    assert_unread_live(&profile, initial - changed);
    reader.send("u");
    assert_unread_live(&profile, initial);
    rebuild_large_unread(&mut reader, initial, starred);

    assert_eq!(apply_bench_bulk(&mut reader, "aA"), (initial, initial));
    assert_unread_live(&profile, 0);
    println!(
        "Writable run peak child working set KiB: {:?}",
        reader
            .child
            .process_id()
            .and_then(|pid| child_memory_kib(pid, true))
    );
    reader.quit();
}

#[test]
fn subscription_diagnostics_can_be_edited_and_inherited_from_the_tui() {
    let profile = Profile::fixture();
    let wait_setting = |reader: &mut Reader, key: &str, expected: Option<Value>| {
        let start = Instant::now();
        loop {
            let show = profile.json(&["feed", "show", "1"]);
            if show["settings"].get(key) == expected.as_ref() {
                break;
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "field {key} not updated: {}",
                show["settings"]
            );
            reader.process();
        }
    };
    let mut reader = Reader::start(&profile, &[]);
    reader.expect("A walk through Kyoto");
    reader.send("fs");
    reader.expect("Subscription");
    reader.send("e");
    reader.expect("Feed setting");
    reader.send("stale_after=\"2h\"\r");
    wait_setting(&mut reader, "stale_after", Some(serde_json::json!("2h")));
    reader.send("fs");
    reader.expect("Subscription settings · e Edit");
    reader.expect("stale_after: \"2h\" (feed)");
    reader.send("e");
    reader.expect("Feed setting (");
    reader.send("surge_threshold=17\r");
    wait_setting(&mut reader, "surge_threshold", Some(serde_json::json!(17)));
    reader.send("fs");
    reader.expect("Subscription settings · e Edit");
    reader.send("e");
    reader.expect("Feed setting (");
    reader.send("stale_after=inherit\r");
    wait_setting(&mut reader, "stale_after", None);
    reader.send("fs");
    reader.expect("Subscription settings · e Edit");
    reader.expect("stale_after: \"30d\" (inherited)");
    reader.send("q");
    reader.wait_screen("subscription settings closed", |screen| {
        !screen.contains("Subscription settings · e Edit")
    });
    reader.quit();
}
/// Benchmark large browse switching and the preview path without any durable
/// edits. Use an explicitly marked clone and a pinned baseline or candidate
/// executable, so the same harness can exercise different schema versions.
#[test]
#[ignore = "requires a separately marked preview clone and pinned release executable"]
fn release_snapshot_and_preview_distribution() {
    let supplied = PathBuf::from(std::env::var_os("PERCH_TUI_PREVIEW_BENCH").unwrap());
    assert!(supplied.is_absolute());
    let path = supplied.canonicalize().unwrap();
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()
        .unwrap();
    let data = path.parent().unwrap();
    assert!(data.starts_with(target));
    assert!(
        data.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("phase3-preview-pty-")
    );
    assert!(data.join("PERCH-MUTABLE-TUI-BENCH").is_file());
    assert!(!data.join("PERCH-SYNTHETIC").exists());
    assert_eq!(path.file_name().unwrap(), "perch.db");
    let binary = PathBuf::from(std::env::var_os("PERCH_TUI_RELEASE").unwrap())
        .canonicalize()
        .unwrap();
    let unread: usize =
        std::env::var("PERCH_TUI_PREVIEW_UNREAD").map_or(100_000, |x| x.parse().unwrap());
    let mut profile = Profile::fixture();
    profile.benchmark_data = Some(data.to_path_buf());
    fs::write(
        profile.root.path().join("config/config.toml"),
        "[general]\noffline=true\nremember_ui=false\n[storage]\nretention='unlimited'\n[logging]\nlevel='debug'\njson=true\n[ui.articles]\nauto_mark_read=false\n",
    ).unwrap();
    let mut reader = Reader::start_binary(&profile, &binary, &[]);
    reader.expect_rank(1, unread);
    let default_changed = next_bulk_preview(&mut reader, "ar").1;
    assert_eq!(default_changed, unread);
    dismiss_bulk_preview(&mut reader);
    let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for i in 0..=20 {
        let full_at = Instant::now();
        reader.send("ga");
        reader.expect_rank(1, unread * 10);
        let full = full_at.elapsed();
        reader.send("gu");
        reader.expect_rank(1, unread);
        let (older, changed, ao) = next_bulk_preview(&mut reader, "ao");
        assert!(older < unread && changed > 0 && older == changed);
        dismiss_bulk_preview(&mut reader);
        let (selected, changed, ar) = next_bulk_preview(&mut reader, "ar");
        assert_eq!((selected, changed), (unread, unread));
        dismiss_bulk_preview(&mut reader);
        let (selected, changed, aa) = next_bulk_preview(&mut reader, "aA");
        assert_eq!((selected, changed), (unread, unread));
        dismiss_bulk_preview(&mut reader);
        if i > 0 {
            for (values, time) in samples.iter_mut().zip([full, ao, ar, aa]) {
                values.push(time.as_secs_f64() * 1000.0);
            }
        }
    }
    assert_unread_live(&profile, unread);
    reader.quit();
    for (label, values) in [
        "full snapshot switch",
        "ao after view change",
        "ar settled",
        "aA settled",
    ]
    .into_iter()
    .zip(&mut samples)
    {
        values.sort_by(f64::total_cmp);
        println!(
            "{label}, unread={unread}, n={}: p50={:.3}ms p95={:.3}ms max={:.3}ms",
            values.len(),
            values[9],
            values[18],
            values[19]
        );
    }
}

fn synthetic_body(screen: &str) -> bool {
    [
        "東京 大阪 日本語",
        "A small bird follows news",
        "Perch writes about books",
    ]
    .into_iter()
    .any(|part| screen.contains(part))
}

fn reader_headline(header: &str, first_row: &str) -> Option<String> {
    (!header.contains('│') && !header.trim().is_empty() && !first_row.contains('│'))
        .then(|| header.trim().to_owned())
}

fn selected_headline(first_row: &str) -> Option<&str> {
    first_row
        .split_once('>')
        .map(|(_, headline)| headline.trim())
}

fn first_rows(reader: &Reader) -> (String, String) {
    let mut rows = reader.parser.screen().rows(0, COLS);
    (rows.next().unwrap(), rows.next().unwrap())
}

fn wait_frame(reader: &mut Reader, label: &str, predicate: impl Fn(&str, &str, &str) -> bool) {
    let start = Instant::now();
    loop {
        reader.process();
        let (header, first_row) = first_rows(reader);
        let screen = reader.parser.screen().contents();
        if predicate(&header, &first_row, &screen) {
            return;
        }
        let status = reader.child.try_wait().unwrap();
        assert!(
            status.is_none() && start.elapsed() < TIMEOUT,
            "expected {label:?}, status {status:?}, header {header:?}, first row {first_row:?}"
        );
    }
}

#[test]
#[ignore = "requires synthetic corpus and a built release executable; no writes to the corpus"]
fn release_reader_and_feed_switch_distribution() {
    let path = PathBuf::from(std::env::var_os("PERCH_TUI_BENCH").unwrap())
        .canonicalize()
        .unwrap();
    let data = path.parent().unwrap();
    assert_eq!(path.file_name().unwrap(), "perch.db");
    assert!(data.join("PERCH-SYNTHETIC").is_file());
    let binary = PathBuf::from(std::env::var_os("PERCH_TUI_RELEASE").unwrap())
        .canonicalize()
        .unwrap();
    let db = Store::reader(&path).unwrap();
    let stats = db.stats().unwrap();
    assert!(stats.articles >= 300_000 && stats.unread >= 100);
    drop(db);

    let mut profile = Profile::fixture();
    profile.benchmark_data = Some(data.to_path_buf());
    fs::write(
        profile.root.path().join("config/config.toml"),
        "[general]\noffline=true\nremember_ui=false\n[ui.datetime]\ntimezone='UTC'\n",
    )
    .unwrap();
    let mut reader = Reader::start_binary(&profile, &binary, &["--read-only"]);
    reader.expect_rank(1, stats.unread as usize);
    reader.wait_screen("preview with synthetic body", synthetic_body);

    let mut samples: [Vec<f64>; 3] = Default::default();
    let mut title = String::new();
    for round in 0..=20 {
        let start = Instant::now();
        reader.send("\r");
        wait_frame(
            &mut reader,
            "cached article body in Reader",
            |header, row, screen| {
                reader_headline(header, row).is_some_and(|display| {
                    !display.is_empty() && (title.is_empty() || display == title)
                }) && synthetic_body(screen)
            },
        );
        let cached = start.elapsed();
        let (header, row) = first_rows(&reader);
        title = reader_headline(&header, &row).unwrap();
        let start = Instant::now();
        reader.send("J");
        wait_frame(
            &mut reader,
            "different article body in Reader",
            |header, row, screen| {
                reader_headline(header, row)
                    .is_some_and(|display| !display.is_empty() && display != title)
                    && synthetic_body(screen)
            },
        );
        let moved = start.elapsed();
        let (header, row) = first_rows(&reader);
        title = reader_headline(&header, &row).unwrap();
        reader.send("q");
        wait_frame(
            &mut reader,
            "list and populated preview after Reader close",
            |header, row, screen| reader_headline(header, row).is_none() && synthetic_body(screen),
        );
        if round != 0 {
            samples[0].push(cached.as_secs_f64() * 1000.0);
            samples[1].push(moved.as_secs_f64() * 1000.0);
        }
    }
    reader.send("gg");
    reader.expect_rank(1, stats.unread as usize);
    wait_frame(&mut reader, "selected row at top", |_, row, _| {
        selected_headline(row).is_some()
    });
    // Initial per-feed unread counts are independent of the first page and
    // Reader rendering. Warm switch timing starts only after counts are live.
    let sidebar_started = Instant::now();
    while !reader.parser.screen().rows(0, COLS / 5).any(|row| {
        row.contains("bench.invalid")
            && row
                .split(" / ")
                .next()
                .unwrap()
                .replace(',', "")
                .split_whitespace()
                .last()
                .and_then(|n| n.parse::<usize>().ok())
                .is_some_and(|n| n > 0)
    }) {
        reader.process();
        assert!(
            sidebar_started.elapsed() < TIMEOUT,
            "bench feed unread counts never became ready"
        );
    }
    for round in 0..=20 {
        let (prior, row) = first_rows(&reader);
        let former = selected_headline(&row).unwrap();
        let start = Instant::now();
        reader.send("]");
        wait_frame(
            &mut reader,
            "new feed and its first populated article row",
            |head, row, _| {
                head != prior
                    && head.contains("https://bench.invalid/feed/")
                    && head.contains("1/")
                    && selected_headline(row).is_some_and(|selected| selected != former)
            },
        );
        let switched = start.elapsed();
        if round != 0 {
            samples[2].push(switched.as_secs_f64() * 1000.0);
        }
    }
    reader.quit();
    for (name, times) in [
        "cached Reader body",
        "new Reader body",
        "feed first populated frame",
    ]
    .into_iter()
    .zip(&mut samples)
    {
        times.sort_by(f64::total_cmp);
        println!(
            "{} rows at {COLS}x{ROWS}: {name}: n={} p50={:.3}ms p95={:.3}ms max={:.3}ms",
            stats.articles,
            times.len(),
            times[9],
            times[18],
            times[19]
        );
    }
}

fn click_sidebar(reader: &mut Reader, label: &str) {
    let index = reader
        .parser
        .screen()
        .rows(0, COLS / 5)
        .position(|row| row.contains(label))
        .unwrap_or_else(|| panic!("sidebar label {label:?} is not visible"));
    let y = index + 1;
    // One SGR press/release in terminal grid coordinates; bypasses the
    // deliberate 125ms dwell used for navigating the sidebar with j/k.
    reader.send(&format!("\x1b[<0;5;{y}M\x1b[<0;5;{y}m"));
}

fn scoped_header(header: &str, label: &str, rank: &str) -> bool {
    let center = header.chars().skip(28).collect::<String>();
    center.contains(label)
        && center
            .split_whitespace()
            .any(|token| token.starts_with(rank))
}

#[test]
#[ignore = "requires the isolated Phase4 curated synthetic corpus and release executable"]
fn release_curated_feed_scope_switches() {
    let path = PathBuf::from(std::env::var_os("PERCH_TUI_BENCH").unwrap())
        .canonicalize()
        .unwrap();
    let data = path.parent().unwrap();
    assert_eq!(path.file_name().unwrap(), "perch.db");
    assert!(data.join("PERCH-SYNTHETIC").is_file());
    let binary = PathBuf::from(std::env::var_os("PERCH_TUI_RELEASE").unwrap())
        .canonicalize()
        .unwrap();
    let sizes = [
        ("BenchFeed-00000", 0),
        ("BenchFeed-00020", 20),
        ("BenchFeed-00200", 200),
        ("BenchFeed-02000", 2_000),
        ("BenchFeed-20000", 20_000),
        ("Bench Folder", 20_220),
    ];
    let db = Store::reader(&path).unwrap();
    let stats = db.stats().unwrap();
    let feeds = db.feeds().unwrap();
    for &(title, _) in &sizes[..5] {
        assert!(
            feeds
                .iter()
                .any(|f| f.title == title && f.url.starts_with("https://phase4.invalid/"))
        );
    }
    let articles = stats.articles as usize;
    let broad_total = articles - articles.div_ceil(357);
    assert!(articles >= 1_000_000);
    drop(db);
    let mut profile = Profile::fixture();
    profile.benchmark_data = Some(data.to_path_buf());
    fs::write(profile.root.path().join("config/config.toml"),
        "[general]\noffline=true\nremember_ui=false\n[ui.mouse]\nenabled=true\n[ui.datetime]\ntimezone='UTC'\n").unwrap();
    fs::write(
        profile.root.path().join("config/searches.toml"),
        "[[searches]]\nid='phase4-broad'\nname='Bench Saved'\nquery='title:Daily'\n",
    )
    .unwrap();
    let mut reader = Reader::start_binary(&profile, &binary, &["--read-only"]);
    reader.expect_rank(1, stats.unread as usize);
    let feeds_only = std::env::var_os("PERCH_TUI_SCOPES_FEEDS_ONLY").is_some_and(|v| v == "1");
    if !feeds_only {
        // Keep the curated, pinned subscriptions and Saved Searches visible.
        click_sidebar(&mut reader, "news");
        reader.send("\x1b[D");
        reader.wait_screen(
            "saved search after collapsing unrelated subscriptions",
            |screen| screen.contains("Bench Saved"),
        );
    }
    let pairs = &sizes[..if feeds_only { 5 } else { 6 }];
    let mut samples: [Vec<f64>; 8] = Default::default();
    for round in 0..=20 {
        for (&(label, count), series) in pairs.iter().zip(&mut samples) {
            let start = Instant::now();
            click_sidebar(&mut reader, label);
            let visible_rank = if count == 0 { "0/" } else { "1/" };
            wait_frame(&mut reader, label, |head, row, _| {
                scoped_header(head, label, visible_rank)
                    && (count == 0 || selected_headline(row).is_some())
            });
            let first = start.elapsed();
            reader.expect_rank(usize::from(count != 0), count);
            if round != 0 {
                series.push(first.as_secs_f64() * 1000.0);
            }
        }
        if feeds_only {
            continue;
        }
        let start = Instant::now();
        click_sidebar(&mut reader, "Bench Saved");
        wait_frame(&mut reader, "saved search prefix", |head, row, _| {
            scoped_header(head, "Bench Saved", "1/…") && selected_headline(row).is_some()
        });
        let saved = start.elapsed();
        let start = Instant::now();
        click_sidebar(&mut reader, "BenchFeed-00020");
        wait_frame(
            &mut reader,
            "short subscription replaces in-flight saved search",
            |head, row, _| {
                scoped_header(head, "BenchFeed-00020", "1/") && selected_headline(row).is_some()
            },
        );
        let superseded = start.elapsed();
        reader.expect_rank(1, 20);
        if round != 0 {
            samples[6].push(saved.as_secs_f64() * 1000.0);
            samples[7].push(superseded.as_secs_f64() * 1000.0);
        }
    }
    if !feeds_only {
        click_sidebar(&mut reader, "Bench Saved");
        reader.expect_rank(1, broad_total);
    }
    reader.quit();
    for (name, times) in sizes
        .into_iter()
        .map(|(name, _)| name)
        .chain(["saved search prefix", "short from active broad scan"])
        .zip(&mut samples)
        .take(if feeds_only { 5 } else { 8 })
    {
        times.sort_by(f64::total_cmp);
        println!(
            "{articles} rows at {COLS}x{ROWS}: {name}: n={} p50={:.3}ms p95={:.3}ms max={:.3}ms",
            times.len(),
            times[9],
            times[18],
            times[19]
        );
    }
}

fn benchmark_cli(binary: &Path, profile: &Profile, args: &[&str]) -> Value {
    let result = Command::new(binary)
        .env_clear()
        .envs(profile.env())
        .current_dir(profile.root.path().join("client"))
        .args(["--format", "json", "--non-interactive"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(result.status.success(), "{args:?}: {result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

fn accept_complete_loopback_request(listener: &TcpListener, path: &str) -> std::net::TcpStream {
    let start = Instant::now();
    let request = format!("GET {path} HTTP/1.1\r\n");
    listener.set_nonblocking(true).unwrap();
    while start.elapsed() < TIMEOUT {
        match listener.accept() {
            Ok((mut stream, addr)) => {
                assert!(addr.ip().is_loopback());
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_millis(500)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut part = [0; 2048];
                while bytes.len() < 8192 && !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                    let Ok(n) = stream.read(&mut part) else { break };
                    if n == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&part[..n]);
                }
                if bytes.starts_with(request.as_bytes())
                    && bytes.windows(4).any(|window| window == b"\r\n\r\n")
                {
                    return stream;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(POLL),
            Err(error) => panic!("held loopback refresh: {error}"),
        }
    }
    panic!("no complete request to the private loopback feed arrived");
}

fn assert_http_waiting(stream: &std::net::TcpStream) {
    let mut next = [0_u8];
    assert!(
        matches!(
            stream.peek(&mut next),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        ),
        "the requesting client must still be waiting for the first response byte"
    );
}

#[test]
#[ignore = "mutates only a new explicitly marked curated 1M clone; actual isolated loopback refresh"]
fn release_feed_switches_during_held_http_refresh() {
    let work = PathBuf::from(std::env::var_os("PERCH_TUI_REFRESH_WORK").unwrap())
        .canonicalize()
        .unwrap();
    assert!(
        work.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("phase4-active-refresh-")
    );
    assert!(work.join("PERCH-ACTIVE-REFRESH-BENCH").is_file());
    assert!(
        !work.join("PERCH-SYNTHETIC").exists(),
        "never use the read-only baseline"
    );
    let binary = PathBuf::from(std::env::var_os("PERCH_TUI_RELEASE").unwrap())
        .canonicalize()
        .unwrap();
    let path = work.join("perch.db");
    assert!(path.is_file());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let local = listener.local_addr().unwrap();
    let lock = ProfileLock::try_acquire(&work)
        .unwrap()
        .expect("exclusive unused benchmark clone");
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.stats().unwrap().articles,
        1_000_000,
        "use a fresh clone"
    );
    let feeds = store.feeds().unwrap();
    assert!(
        !feeds.iter().any(|f| f.title == "Bench Loopback"),
        "already used clone"
    );
    for name in ["BenchFeed-00020", "BenchFeed-20000"] {
        assert!(
            feeds
                .iter()
                .any(|f| f.title == name && f.url.starts_with("https://phase4.invalid/"))
        );
    }
    let unread = store.unread().unwrap() as usize;
    let loopback = store
        .add_feed(&Feed {
            url: format!("http://{local}/phase4-held-refresh"),
            title: "Bench Loopback".into(),
            pinned: true,
            ..Feed::default()
        })
        .unwrap();
    drop(store);
    drop(lock);
    let mut profile = Profile::fixture();
    profile.benchmark_data = Some(work);
    fs::write(
        profile.root.path().join("config/config.toml"),
        "[general]\nremember_ui=false\n[refresh]\nstartup=false\ninterval='manual'\n[backup]\ndaily=false\n[ui.mouse]\nenabled=true\n[ui.datetime]\ntimezone='UTC'\n[network]\ntimeout='45s'\n[network.proxy]\nmode='off'\n[notifications]\nenabled=false\n",
    ).unwrap();
    let mut reader = Reader::start_binary(&profile, &binary, &[]);
    reader.expect_rank(1, unread);
    let job = benchmark_cli(
        &binary,
        &profile,
        &[
            "update",
            "--background",
            "--force",
            "--feed",
            &loopback.to_string(),
        ],
    );
    let id = job["job_id"]
        .as_u64()
        .expect("refresh accepted")
        .to_string();
    let mut stream = accept_complete_loopback_request(&listener, "/phase4-held-refresh");
    let held = Instant::now();
    stream.set_nonblocking(true).unwrap();
    assert_eq!(
        benchmark_cli(&binary, &profile, &["job", "status", &id])["state"],
        "running"
    );
    let labels = [
        ("BenchFeed-00020", 20),
        ("BenchFeed-20000", 20_000),
        ("Bench Folder", 20_220),
    ];
    let mut samples: [Vec<f64>; 3] = Default::default();
    // One warm-up and twenty observations per sidebar scope, all before the
    // mock server supplies even the response headers. The process still
    // owns this profile and its only requested URL is the loopback server.
    for round in 0..=20 {
        for ((label, count), series) in labels.into_iter().zip(&mut samples) {
            assert_http_waiting(&stream);
            let then = Instant::now();
            click_sidebar(&mut reader, label);
            wait_frame(&mut reader, label, |head, row, _| {
                scoped_header(head, label, "1/") && selected_headline(row).is_some()
            });
            let first = then.elapsed();
            reader.expect_rank(1, count);
            assert_http_waiting(&stream);
            if round > 0 {
                series.push(first.as_secs_f64() * 1000.0);
            }
        }
    }
    assert_eq!(
        benchmark_cli(&binary, &profile, &["job", "status", &id])["state"],
        "running"
    );
    assert_http_waiting(&stream);
    println!(
        "One complete local HTTP GET held without response for {:.3}ms",
        held.elapsed().as_secs_f64() * 1000.0
    );
    stream.set_nonblocking(false).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    let xml = format!(
        "<rss version=\"2.0\"><channel><title>Bench Loopback</title><link>http://{local}/</link><description>Isolated benchmark</description><item><title>Phase4 held refresh arrival</title><guid isPermaLink=\"false\">phase4-held-once</guid><link>http://{local}/fresh</link></item></channel></rss>"
    );
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}", xml.len()).unwrap();
    drop(stream);
    let saved = Instant::now();
    loop {
        let status = benchmark_cli(&binary, &profile, &["job", "status", &id]);
        if status["state"] == "succeeded" {
            break;
        }
        assert_eq!(status["state"], "running", "loopback refresh: {status}");
        assert!(saved.elapsed() < TIMEOUT);
        reader.process();
    }
    reader.expect_rank(1, 20_220);
    click_sidebar(&mut reader, "Bench Loopback");
    reader.expect("Phase4 held refresh arrival");
    reader.expect_rank(1, 1);
    reader.quit();
    assert_eq!(
        Store::reader(&path).unwrap().stats().unwrap().articles,
        1_000_001
    );
    for ((name, _), times) in labels.into_iter().zip(&mut samples) {
        times.sort_by(f64::total_cmp);
        println!(
            "1M active HTTP refresh {COLS}x{ROWS}: {name}: n={} p50={:.3}ms p95={:.3}ms max={:.3}ms",
            times.len(),
            times[9],
            times[18],
            times[19]
        );
    }
}

#[test]
#[ignore = "requires synthetic corpus and the timing-enabled release executable"]
fn release_trace_ready_to_flush_by_input_class() {
    let path = PathBuf::from(std::env::var_os("PERCH_TUI_BENCH").unwrap())
        .canonicalize()
        .unwrap();
    let data = path.parent().unwrap();
    assert_eq!(path.file_name().unwrap(), "perch.db");
    assert!(data.join("PERCH-SYNTHETIC").is_file());
    let binary = PathBuf::from(std::env::var_os("PERCH_TUI_RELEASE").unwrap())
        .canonicalize()
        .unwrap();
    let db = Store::reader(&path).unwrap();
    let stats = db.stats().unwrap();
    assert!(stats.articles >= 300_000);
    let unread = stats.unread as usize;
    drop(db);
    let mut profile = Profile::fixture();
    profile.benchmark_data = Some(data.to_path_buf());
    let trace = profile.root.path().join("trace.tsv");
    let mut reader = Reader::start_with(
        &profile,
        &binary,
        &["--read-only"],
        &[("PERCH_TUI_TIMINGS", &trace)],
    );
    reader.expect_rank(1, unread);
    let mut sequence = Vec::new();
    // Explicitly encode the expected physical action; each frame barrier keeps
    // input tasks distinct. A single resize can be traced independently of keys.
    for iteration in 0..=20 {
        let mut key = |reader: &mut Reader, keys, label, rank| {
            reader.send(keys);
            reader.expect_rank(rank, unread);
            sequence.push(("key", label, iteration));
        };
        key(&mut reader, "j", "cursor", 2);
        key(&mut reader, "k", "cursor", 1);
        key(&mut reader, "\x1b[F", "cross-page", unread);
        key(&mut reader, "\x1b[H", "cross-page", 1);
        reader.send("\x1b[6~");
        let total = format!("/{unread}");
        reader.wait_screen("in-page scroll", |screen| {
            screen
                .split(|c: char| !(c.is_ascii_digit() || c == '/'))
                .any(|word| {
                    word.strip_suffix(&total)
                        .and_then(|x| x.parse::<usize>().ok())
                        .is_some_and(|i| (2..150).contains(&i))
                })
        });
        sequence.push(("key", "in-page-scroll", iteration));
        reader.send("\x1b[H");
        reader.expect_rank(1, unread);
        sequence.push(("key", "in-page-scroll", iteration));

        reader.resize(10, 40);
        reader.wait_screen("actual narrow frame", |s| {
            s.lines()
                .next()
                .is_some_and(|h| h.trim_start().starts_with('▸') && h.contains("All Unread"))
        });
        sequence.push(("resize", "resize", iteration));
        // Separate the two deliberate resize events with actual acknowledged
        // movement. The terminal may emit redundant native resize events.
        reader.send("j");
        reader.expect_rank(2, unread);
        sequence.push(("key", "cursor-narrow", iteration));
        reader.send("k");
        reader.expect_rank(1, unread);
        sequence.push(("key", "cursor-narrow", iteration));
        reader.resize(ROWS, COLS);
        reader.expect("Feeds");
        sequence.push(("resize", "resize", iteration));

        let selection = format!("{unread} selected");
        reader.send("\x01");
        reader.expect(&selection);
        sequence.push(("key", "range-selection", iteration));
        reader.send("\x1b");
        reader.wait_screen("range cleared", |screen| !screen.contains(&selection));
        sequence.push(("key", "range-selection", iteration));
    }
    reader.quit();
    let raw = fs::read_to_string(&trace).unwrap();
    if std::env::var_os("PERCH_TUI_KEEP_TRACE").is_some_and(|v| v == "1") {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tools");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!(
                "phase3-tui-trace-{}-{}.tsv",
                stats.articles,
                std::process::id()
            )),
            &raw,
        )
        .unwrap();
    }
    let mut measured = std::collections::BTreeMap::new();
    let mut identities = std::collections::HashMap::new();
    let mut mapping = sequence.into_iter().peekable();
    for row in raw.lines().skip(1) {
        let cols = row.split('\t').collect::<Vec<_>>();
        assert_eq!(cols.len(), 11, "{row}");
        if !matches!(cols[2], "key" | "resize") {
            continue;
        }
        let seq: u64 = cols[0].parse().unwrap();
        let case = if cols[10] == "feedback" {
            let Some(&(category, operation, iteration)) = mapping.peek() else {
                break;
            };
            // ConPTY can report an unsolicited startup resize, and terminal
            // dimensions can be reported twice around a resize. The key
            // checkpoints prevent duplicates from satisfying two planned resizes.
            if cols[2] == "resize" && category != "resize" {
                continue;
            }
            assert_eq!(cols[2], category, "unexpected trace event {row}");
            mapping.next();
            identities.insert(seq, (operation, iteration));
            (operation, iteration)
        } else {
            let Some(&event) = identities.get(&seq) else {
                continue;
            };
            event
        };
        if case.1 == 0 {
            continue;
        }
        let parts = std::array::from_fn::<_, 6, _>(|i| cols[i + 4].parse::<f64>().unwrap() / 1e6);
        measured
            .entry((case.0, cols[10]))
            .or_insert_with(Vec::new)
            .push([
                parts.iter().sum(),
                parts[0],
                parts[1],
                parts[2],
                parts[3],
                parts[4],
                parts[5],
            ]);
    }
    assert!(
        mapping.next().is_none(),
        "all sent events must have trace feedback"
    );
    for ((name, stage), group) in measured {
        let results = (0..7)
            .map(|column| {
                let mut a = group.iter().map(|v| v[column]).collect::<Vec<_>>();
                a.sort_by(f64::total_cmp);
                let n = a.len();
                format!(
                    "{:.3}/{:.3}/{:.3}",
                    a[(n - 1) / 2],
                    a[(n * 95).div_ceil(100) - 1],
                    a[n - 1]
                )
            })
            .collect::<Vec<_>>();
        println!(
            "{} rows: {name}/{stage}, n={} ms p50/p95/max: total {}, read {}, decide {}, apply {}, queued {}, draw {}, flush {}",
            stats.articles,
            group.len(),
            results[0],
            results[1],
            results[2],
            results[3],
            results[4],
            results[5],
            results[6]
        );
    }
}
