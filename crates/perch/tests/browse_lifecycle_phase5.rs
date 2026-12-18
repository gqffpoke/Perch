//! Opt-in Phase 5 real-process stress on a distinct writable synthetic profile.
//! Run once per 300k/1M clone; never tests a live profile.
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use perch_platform::ProfileLock;
use perch_storage::{Entry, Feed, Store};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::Value;

const ROWS: u16 = 45;
const COLS: u16 = 160;
const TIMEOUT: Duration = Duration::from_secs(25);
const NARROW: &str = "P5 Narrow";
const SAVED: &str = "P5 Saved";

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
        a: Option<u8>,
        b: Option<u8>,
        p: &[&[u16]],
        c: char,
    ) {
        if c == 'n' && a.is_none() && b.is_none() && p == [&[6]] {
            let (row, col) = screen.cursor_position();
            self.send(&format!("\x1b[{};{}R", row + 1, col + 1));
        }
    }
}
struct Profile {
    root: tempfile::TempDir,
    data: PathBuf,
    binary: PathBuf,
}
impl Profile {
    fn vars(&self) -> Vec<(&'static str, PathBuf)> {
        let root = self.root.path();
        let scratch = root.join("scratch");
        let mut vars = vec![
            ("PERCH_PROFILE", "default".into()),
            ("PERCH_CONFIG_DIR", root.join("config")),
            ("PERCH_DATA_DIR", self.data.clone()),
            ("HOME", root.to_path_buf()),
            ("USERPROFILE", root.to_path_buf()),
            ("LOCALAPPDATA", root.to_path_buf()),
            ("TERM", "xterm-256color".into()),
            ("LANG", "C.UTF-8".into()),
            ("TEMP", scratch.clone()),
            ("TMP", scratch.clone()),
            ("TMPDIR", scratch),
        ];
        for key in ["SystemRoot", "WINDIR", "PATH", "LLVM_PROFILE_FILE"] {
            if let Some(value) = std::env::var_os(key) {
                vars.push((key, value.into()));
            }
        }
        vars
    }
    fn config(&self, width: usize) {
        let path = self.root.path().join("config/config.toml");
        fs::write(path, format!(
            "[general]\nremember_ui=false\n[backup]\ndaily=false\n[refresh]\nstartup=false\ninterval='manual'\n[network]\ntimeout='45s'\n[network.proxy]\nmode='off'\n[notifications]\nenabled=false\n[ui.layout]\nsidebar_width='{width}%'\n[ui.articles]\nauto_mark_read=false\n"
        )).unwrap();
    }
    fn effective_width(&self) -> String {
        let settings = self.call(&["config", "show", "--effective"]);
        assert!(settings.status.success(), "{settings:?}");
        let parsed: toml::Value =
            toml::from_str(std::str::from_utf8(&settings.stdout).unwrap()).unwrap();
        parsed["ui"]["layout"]["sidebar_width"]
            .as_str()
            .unwrap()
            .into()
    }
    fn await_width(&self, ui: &mut Terminal, width: &str) {
        let start = Instant::now();
        while self.effective_width() != width {
            assert!(
                start.elapsed() < TIMEOUT,
                "new effective configuration was never published"
            );
            ui.pump();
        }
    }
    fn call(&self, args: &[&str]) -> Output {
        Command::new(&self.binary)
            .env_clear()
            .envs(self.vars())
            .current_dir(self.root.path())
            .args(["--format", "json", "--non-interactive"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let r = self.call(args);
        assert!(r.status.success(), "{args:?}: {r:?}");
        serde_json::from_slice(&r.stdout).unwrap()
    }
    fn sql_output(&self, sql: &str) -> Output {
        let tool = std::env::var_os("PERCH_PHASE5_SQLITE").unwrap_or_else(|| "sqlite3".into());
        Command::new(tool)
            .args(["-batch", "-bail", "-cmd", ".timeout 1000"])
            .arg(self.data.join("perch.db"))
            .arg(sql)
            .output()
            .expect("sqlite3 executable is required for deterministic fixture-only SQL")
    }
    fn sql(&self, sql: &str) -> String {
        let r = self.sql_output(sql);
        assert!(r.status.success(), "fixture SQL: {r:?}");
        String::from_utf8(r.stdout).unwrap()
    }
    fn checkpoint(&self) {
        let start = Instant::now();
        loop {
            let r = self.sql_output("PRAGMA wal_checkpoint(TRUNCATE);");
            if r.status.success() {
                let text = String::from_utf8(r.stdout).unwrap();
                if text.trim() == "0|0|0" {
                    return;
                }
                assert!(text.starts_with("1|"), "checkpoint: {text:?}");
            } else {
                assert!(
                    String::from_utf8_lossy(&r.stderr).contains("database is locked (5)"),
                    "checkpoint failed: {r:?}"
                );
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "a reader or writer still pins the fixture WAL"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn resources(&self, pid: u32, phase: &str) -> Stats {
        let mut stats = Stats::process(pid);
        let scratch = self.root.path().join("scratch");
        stats.temp = fs::read_dir(scratch).unwrap().count();
        stats.wal = fs::metadata(self.data.join("perch.db-wal")).map_or(0, |m| m.len());
        println!("{phase} pid={pid} {stats:?}");
        stats
    }
}
struct Terminal {
    child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
    frames: mpsc::Receiver<Vec<u8>>,
    parser: vt100::Parser<Input>,
    #[cfg(unix)]
    mode: String,
}
impl Terminal {
    fn start(profile: &Profile) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                ..Default::default()
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(&profile.binary);
        cmd.cwd(profile.root.path());
        cmd.env_clear();
        for (k, v) in profile.vars() {
            cmd.env(k, v);
        }
        let mut stdout = pair.master.try_clone_reader().unwrap();
        let stdin = pair.master.take_writer().unwrap();
        #[cfg(unix)]
        let mode = format!("{:?}", pair.master.get_termios().unwrap());
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let (out, frames) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = [0; 8192];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 || out.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            master: pair.master,
            frames,
            parser: vt100::Parser::new_with_callbacks(
                std::num::NonZeroU16::new(ROWS).unwrap(),
                std::num::NonZeroU16::new(COLS).unwrap(),
                0,
                Input(stdin),
            ),
            #[cfg(unix)]
            mode,
        }
    }
    fn pid(&self) -> u32 {
        self.child.process_id().unwrap()
    }
    fn pump(&mut self) {
        if let Ok(bytes) = self.frames.recv_timeout(Duration::from_millis(15)) {
            self.parser.process(&bytes);
        }
        for bytes in self.frames.try_iter().take(64) {
            self.parser.process(&bytes);
        }
    }
    fn rows(&self) -> Vec<String> {
        self.parser.screen().rows(0, COLS).collect()
    }
    fn wait(&mut self, label: &str, mut condition: impl FnMut(&[String]) -> bool) {
        let start = Instant::now();
        loop {
            self.pump();
            let rows = self.rows();
            if condition(&rows) {
                return;
            }
            assert!(
                self.child.try_wait().unwrap().is_none() && start.elapsed() < TIMEOUT,
                "{label}:\n{}",
                rows.join("\n")
            );
        }
    }
    fn expect(&mut self, label: &str) {
        self.wait(label, |r| r.iter().any(|x| x.contains(label)));
    }
    fn range(&mut self, scope: &str, count: Option<usize>) {
        let rank = count.map_or("1/…".into(), |n| format!("{}/{n}", usize::from(n != 0)));
        self.wait(&format!("{scope} {rank}"), |r| {
            r[0].contains(scope)
                && !r[0].contains("Previous ·")
                && r[0].split_whitespace().any(|x| x == rank)
        });
    }
    fn send(&mut self, keys: &str) {
        self.parser.callbacks_mut().send(keys);
    }
    fn click(&mut self, label: &str) {
        let pos = self
            .parser
            .screen()
            .rows(0, 31)
            .enumerate()
            .skip(1)
            .find(|(_, row)| row.contains(label))
            .map(|(pos, _)| pos)
            .unwrap_or_else(|| panic!("{label}:\n{}", self.rows().join("\n")));
        let row = pos + 1;
        self.send(&format!("\x1b[<0;5;{row}M\x1b[<0;5;{row}m"));
    }
    fn quit(mut self) {
        let start = Instant::now();
        self.send("qy");
        loop {
            self.pump();
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(status.exit_code(), 0);
                if !self.parser.screen().alternate_screen()
                    && !self.parser.screen().hide_cursor()
                    && self.parser.screen().mouse_protocol_mode() == vt100::MouseProtocolMode::None
                {
                    break;
                }
            }
            assert!(start.elapsed() < TIMEOUT, "terminal or child not released");
        }
        assert_eq!(self.master.get_size().unwrap().rows, ROWS);
        #[cfg(unix)]
        assert_eq!(
            format!("{:?}", self.master.get_termios().unwrap()),
            self.mode
        );
        println!(
            "clean child exit and terminal restoration {}ms",
            start.elapsed().as_millis()
        );
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    handles: u64,
    threads: u64,
    rss_kib: u64,
    visible_scratch: u64,
    temp: usize,
    wal: u64,
}
impl Stats {
    #[cfg(target_os = "linux")]
    fn process(pid: u32) -> Self {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let fds = fs::read_dir(proc.join("fd"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let visible_scratch = fds
            .iter()
            .filter(|f| {
                fs::read_link(f.path()).is_ok_and(|p| p.to_string_lossy().contains("etilqs"))
            })
            .count();
        let status = fs::read_to_string(proc.join("status")).unwrap();
        let field = |k: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(k))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        Self {
            handles: fds.len() as u64,
            threads: field("Threads:"),
            rss_kib: field("VmRSS:"),
            visible_scratch: visible_scratch as u64,
            ..Self::default()
        }
    }
    #[cfg(windows)]
    fn process(pid: u32) -> Self {
        let out = Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("$p=Get-Process -Id {pid}; @($p.HandleCount,$p.Threads.Count,$p.WorkingSet64) -join ' '"))
            .output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let fields = String::from_utf8(out.stdout).unwrap();
        let numbers = fields
            .split_whitespace()
            .map(|x| x.parse::<u64>().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(numbers.len(), 3);
        Self {
            handles: numbers[0],
            threads: numbers[1],
            rss_kib: numbers[2] / 1024,
            ..Self::default()
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    fn process(_: u32) -> Self {
        Self::default()
    }

    fn no_accumulation(self, reference: Self) {
        assert!(
            self.threads <= reference.threads + 2,
            "{reference:?} -> {self:?}"
        );
        assert!(
            self.handles <= reference.handles + 24,
            "{reference:?} -> {self:?}"
        );
        assert!(self.visible_scratch <= reference.visible_scratch + 1);
        assert!(self.temp <= reference.temp + 2, "{reference:?} -> {self:?}");
        assert!(self.rss_kib <= reference.rss_kib + 128 * 1024);
        assert_eq!(self.wal, 0, "{self:?}");
    }
}
fn receive_loopback(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let start = Instant::now();
    loop {
        if let Ok((mut stream, addr)) = listener.accept() {
            assert!(addr.ip().is_loopback());
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            let mut header = Vec::new();
            while header.len() < 8192 && !header.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                if stream.read_exact(&mut byte).is_err() {
                    break;
                }
                header.extend(byte);
            }
            if header.starts_with(b"GET /p5-stress HTTP/1.1\r\n") && header.ends_with(b"\r\n\r\n") {
                return stream;
            }
        }
        assert!(
            start.elapsed() < TIMEOUT,
            "queued loopback refresh did not connect"
        );
        thread::sleep(Duration::from_millis(10));
    }
}
fn respond(mut stream: TcpStream, address: std::net::SocketAddr) {
    let body = format!(
        "<rss version=\"2.0\"><channel><title>P5 Loopback</title><link>http://{address}/</link><description>Fixture</description><item><title>P5 fetched article</title><guid isPermaLink=\"false\">p5-arrival</guid><link>http://{address}/fresh</link></item></channel></rss>"
    );
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
}
fn assert_released(data: &Path) {
    let start = Instant::now();
    loop {
        if ProfileLock::try_acquire(data).unwrap().is_some() {
            return;
        }
        assert!(start.elapsed() < TIMEOUT, "profile lock still held");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "needs a fresh separately marked 300k or 1M SQLite working clone, a native PTY and sqlite3"]
fn repeated_native_browse_lifecycle() {
    let data = PathBuf::from(std::env::var_os("PERCH_PHASE5_BROWSE_WORK").unwrap())
        .canonicalize()
        .unwrap();
    assert!(
        data.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("phase5-browse-")
    );
    assert!(data.join("PERCH-PHASE5-BROWSE").is_file());
    assert!(
        !data.join("PERCH-SYNTHETIC").exists(),
        "never run against the immutable source"
    );
    let binary = std::env::var_os("PERCH_PHASE5_BROWSE_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_perch")))
        .canonicalize()
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("config")).unwrap();
    fs::create_dir(root.path().join("scratch")).unwrap();
    fs::write(
        root.path().join("config/searches.toml"),
        "[[searches]]\nid='p5-saved'\nname='P5 Saved'\nquery='title:Daily'\n",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let profile = Profile { root, data, binary };
    profile.config(20);
    let lock = ProfileLock::try_acquire(&profile.data).unwrap().unwrap();
    let store = Store::open(profile.data.join("perch.db")).unwrap();
    let initial = store.stats().unwrap().articles;
    assert!(matches!(initial, 300_000 | 1_000_000));
    let narrow = store
        .add_feed(&Feed {
            title: NARROW.into(),
            url: "https://phase5.invalid/narrow".into(),
            pinned: true,
            paused: true,
            ..Feed::default()
        })
        .unwrap();
    let fetch = store
        .add_feed(&Feed {
            title: "P5 Loopback".into(),
            url: format!("http://{address}/p5-stress"),
            pinned: true,
            ..Feed::default()
        })
        .unwrap();
    let id = store
        .ingest(
            narrow,
            &[Entry {
                title: "P5 visible original".into(),
                external_id: Some("p5-original".into()),
                ..Entry::default()
            }],
            2_000_000_000_000,
        )
        .unwrap()
        .new[0];
    let unread = store.unread().unwrap() as usize;
    drop(store);
    drop(lock);
    let mut ui = Terminal::start(&profile);
    ui.range("All Unread", Some(unread));
    ui.click("news");
    ui.send("\x1b[D");
    ui.expect(SAVED);
    ui.click(NARROW);
    ui.range(NARROW, Some(1));
    profile.checkpoint();
    let baseline = profile.resources(ui.pid(), "baseline");
    let mut known_high = baseline;

    for round in 0..12 {
        ui.click("All Articles");
        ui.range("All Articles", None);
        ui.send("2aa");
        ui.expect("Wait for a complete list");
        assert!(
            !ui.rows()
                .iter()
                .any(|r| r.contains("[y/N]") || r.contains(" selected"))
        );
        ui.click(NARROW);
        ui.range(NARROW, Some(1));

        ui.send("2\x06title:/Daily/");
        ui.range("title:/Daily/", None);
        ui.send(" title:zzP5Missing\r");
        ui.range("zzP5Missing", Some(0));
        ui.click(NARROW);
        ui.range(NARROW, Some(1));

        ui.click(SAVED);
        ui.range(SAVED, None);
        ui.send("\x03");
        ui.expect("List cancelled");
        ui.send("2R");
        ui.range(SAVED, None);
        ui.click(NARROW);
        ui.range(NARROW, Some(1));

        if round % 3 == 2 {
            profile.checkpoint();
            let higher = profile.resources(ui.pid(), &format!("settled-{round}"));
            higher.no_accumulation(baseline);
            known_high.handles = known_high.handles.max(higher.handles);
            known_high.threads = known_high.threads.max(higher.threads);
            known_high.rss_kib = known_high.rss_kib.max(higher.rss_kib);
            known_high.visible_scratch = known_high.visible_scratch.max(higher.visible_scratch);
        }
    }

    let active = profile.json(&[
        "update",
        "--background",
        "--force",
        "--feed",
        &fetch.to_string(),
    ]);
    let job = active["job_id"].as_u64().unwrap().to_string();
    let stream = receive_loopback(&listener);
    ui.send("2\x06body:/P5NoSuchExactBodyMarkerRegardlessOfArticle/\r");
    ui.wait("unmatched replacement underway before first page", |rows| {
        rows[0].contains("Previous ·")
    });
    profile.config(21);
    profile.await_width(&mut ui, "21%");
    assert_eq!(profile.json(&["job", "status", &job])["state"], "running");
    let still_waiting_for_prefix = ui.rows()[0].contains("Previous ·");
    println!(
        "effective configuration applied during held HTTP; first search page still pending: {still_waiting_for_prefix}"
    );
    ui.click("All Articles");
    ui.range("All Articles", None);
    profile.json(&["article", "star", &id.to_string()]);
    respond(stream, address);
    // The initial broad view is still frozen across the independent writer.
    ui.range("All Articles", Some(initial as usize + 1));
    let started = Instant::now();
    while profile.json(&["job", "status", &job])["state"] != "succeeded" {
        assert!(started.elapsed() < TIMEOUT, "loopback job did not finish");
        ui.pump();
    }
    ui.click("P5 Loopback");
    ui.expect("P5 fetched article");
    ui.range("P5 Loopback", Some(1));

    profile.sql(&format!("CREATE TRIGGER p5_abort_read BEFORE UPDATE OF read_at ON article_states WHEN NEW.article_id={id} AND NEW.read_at IS NOT NULL BEGIN SELECT RAISE(ABORT,'p5 fixture write denied'); END;"));
    ui.click("All Articles");
    ui.range("All Articles", None);
    let reject = profile.call(&["article", "read", &id.to_string()]);
    assert!(!reject.status.success(), "{reject:?}");
    assert!(
        String::from_utf8_lossy(&reject.stderr).contains("p5 fixture write denied"),
        "{reject:?}"
    );
    ui.range("All Articles", Some(initial as usize + 2));
    profile.checkpoint();
    let _ = profile.resources(ui.pid(), "completed-large-snapshot");
    profile.sql("DROP TRIGGER p5_abort_read;");
    assert!(
        Store::reader(profile.data.join("perch.db"))
            .unwrap()
            .article(id)
            .unwrap()
            .read_at
            .is_none()
    );

    ui.click(SAVED);
    ui.range(SAVED, None);
    profile.config(20);
    ui.send("2:reload\r");
    profile.await_width(&mut ui, "20%");
    ui.click(NARROW);
    ui.range(NARROW, Some(1));
    profile.checkpoint();
    // Connecting the HTTP client for the first time can initialize a
    // persistent runtime pool. Compare further browse cycles to the warmed
    // baseline, not to the cold HTTP client's lower thread count.
    let warm_http = profile.resources(ui.pid(), "post-fetch-baseline");
    for _ in 0..6 {
        ui.click("All Articles");
        ui.range("All Articles", None);
        ui.click(SAVED);
        ui.range(SAVED, None);
        ui.click(NARROW);
        ui.range(NARROW, Some(1));
    }
    profile.checkpoint();
    let last = profile.resources(ui.pid(), "last-settled");
    last.no_accumulation(warm_http);
    println!("pre-fetch settled max {known_high:?}");

    ui.click(SAVED);
    ui.range(SAVED, None);
    ui.quit();
    assert_released(&profile.data);
    profile.checkpoint();
    assert_eq!(
        fs::read_dir(profile.root.path().join("scratch"))
            .unwrap()
            .count(),
        0
    );
    let mut reopened = Terminal::start(&profile);
    reopened.range("All Unread", Some(unread + 1));
    reopened.quit();
    assert_released(&profile.data);
    let db = Store::reader(profile.data.join("perch.db")).unwrap();
    assert_eq!(db.stats().unwrap().articles, initial + 2);
    assert!(db.article(id).unwrap().starred);
    if initial == 300_000
        || std::env::var_os("PERCH_PHASE5_FULL_INTEGRITY").is_some_and(|x| x == "1")
    {
        db.check().unwrap();
    } else {
        // The 300k run exercises the application's full multi-index check.
        // Keep the 1M resource stress separate from a prolonged integrity
        // benchmark, but still check SQLite pages and the committed outcomes.
        drop(db);
        assert_eq!(profile.sql("PRAGMA quick_check(1);").trim(), "ok");
    }
}
