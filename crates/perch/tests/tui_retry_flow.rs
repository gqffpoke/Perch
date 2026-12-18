//! Native ConPTY/POSIX PTY regression for the failure-only "re" chord.
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use perch_storage::{Entry, Feed, FetchRecord, Store};
use portable_pty::{Child, CommandBuilder, PtySize, native_pty_system};

const BIN: &str = env!("CARGO_BIN_EXE_perch");
const ROWS: u16 = 33;
const COLS: u16 = 160;
const LIMIT: Duration = Duration::from_secs(24);
const POLL: Duration = Duration::from_millis(20);
const FEEDS: &[&str] = &[
    "ok",
    "conditional",
    "timeout",
    "server-error",
    "maintenance",
    "auth",
    "denied",
    "missing",
    "gone",
    "rate",
    "malformed",
    "paused",
    "removed",
];
const RETRIED: &[&str] = &[
    "auth",
    "denied",
    "gone",
    "malformed",
    "missing",
    "paused",
    "server-error",
    "timeout",
];
const TOKEN: &str = "synthetic-perch-retry-token";

fn run_cli(root: &Path, args: &[&str], expected: i32) {
    let mut command = Command::new(BIN);
    command
        .env_clear()
        .envs(environment(root))
        .current_dir(root);
    let output = command
        .args(["--non-interactive", "--format", "json"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(expected), "{args:?}: {output:?}");
}

fn environment(root: &Path) -> Vec<(&'static str, std::ffi::OsString)> {
    let mut env = vec![
        ("PERCH_CONFIG_DIR",root.join("config").into_os_string()),
        ("PERCH_DATA_DIR",root.join("data").into_os_string()),
        ("PERCH_PROFILE","default".into()),
        ("HOME",root.as_os_str().to_owned()),
        ("USERPROFILE",root.as_os_str().to_owned()),
        ("LOCALAPPDATA",root.as_os_str().to_owned()),
        ("TERM","xterm-256color".into()),
        ("LANG","C.UTF-8".into()),
        ("PERCH_SYNTHETIC_RETRY_OAUTH", format!(r#"{{"access_token":"{TOKEN}","refresh_token":"synthetic-rotation","expires_at":null}}"#).into()),
    ];
    for key in [
        "SystemRoot",
        "WINDIR",
        "PATH",
        "TEMP",
        "TMP",
        "LLVM_PROFILE_FILE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            env.push((key, value));
        }
    }
    env
}

#[derive(Clone, Debug)]
struct Hit {
    path: String,
    conditional: bool,
    expect_auth: bool,
    used_auth: bool,
}

struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    hits: Arc<Mutex<Vec<Hit>>>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(Mutex::new(Vec::<Hit>::new()));
        let shared = hits.clone();
        let done = stop.clone();
        let worker = thread::spawn(move || {
            let mut active = Vec::new();
            while !done.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        let shared = shared.clone();
                        active.push(thread::spawn(move || respond(socket, &shared)));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(POLL)
                    }
                    Err(error) => panic!("private loopback fixture failed: {error}"),
                }
            }
            for worker in active {
                worker.join().unwrap();
            }
        });
        Self {
            address,
            stop,
            hits,
            worker: Some(worker),
        }
    }

    fn hits(&self) -> Vec<Hit> {
        self.hits.lock().unwrap().clone()
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn respond(mut socket: TcpStream, shared: &Mutex<Vec<Hit>>) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut request = String::new();
    reader.read_line(&mut request).unwrap();
    let mut first = request.split_ascii_whitespace();
    let method = first.next().unwrap_or_default();
    let path = first
        .next()
        .unwrap_or_default()
        .trim_start_matches('/')
        .to_owned();
    let (mut conditional, mut expect_auth, mut used_auth) = (false, false, false);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap_or_default();
        if name.eq_ignore_ascii_case("if-none-match") && value.trim() == "\"retry-fixture\"" {
            conditional = true;
        }
        if name.eq_ignore_ascii_case("authorization") {
            used_auth = true;
            expect_auth = value.trim() == format!("Bearer {TOKEN}");
        }
    }
    assert!(method == "GET" || method == "POST");
    let attempt = {
        let mut hits = shared.lock().unwrap();
        let count = hits.iter().filter(|hit| hit.path == path).count() + 1;
        hits.push(Hit {
            path: path.clone(),
            conditional,
            expect_auth,
            used_auth,
        });
        count
    };
    let (status, headers, body) = match path.as_str() {
        "timeout" if attempt == 1 => {
            thread::sleep(Duration::from_millis(1_750));
            return;
        }
        "conditional" if conditional => (
            "304 Not Modified",
            "ETag: \"retry-fixture\"\r\n",
            String::new(),
        ),
        "server-error" | "removed" => ("500 Internal Server Error", "", String::new()),
        "paused" if attempt == 1 => ("500 Internal Server Error", "", String::new()),
        "maintenance" if attempt == 1 => (
            "503 Service Unavailable",
            "Retry-After: 21600\r\n",
            String::new(),
        ),
        "auth" => (
            "401 Unauthorized",
            "WWW-Authenticate: Bearer\r\n",
            String::new(),
        ),
        "denied" => ("403 Forbidden", "", String::new()),
        "missing" => ("404 Not Found", "", String::new()),
        "gone" if attempt <= 2 => ("410 Gone", "", String::new()),
        "rate" if attempt == 1 => (
            "429 Too Many Requests",
            "Retry-After: 5400\r\n",
            String::new(),
        ),
        "malformed" => (
            "200 OK",
            "Content-Type: application/rss+xml\r\n",
            "<broken".into(),
        ),
        "unexpected-token-endpoint" => ("400 Bad Request", "", String::new()),
        _ => (
            "200 OK",
            "Content-Type: application/rss+xml\r\nETag: \"retry-fixture\"\r\n",
            format!(
                "<rss version='2.0'><channel><title>{path}</title><item><guid>{path}</guid><title>Retry fixture article {path}</title><description>Isolated story body</description></item></channel></rss>"
            ),
        ),
    };
    let _ = write!(
        socket,
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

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
    _pty: Box<dyn portable_pty::MasterPty + Send>,
    parser: vt100::Parser<Input>,
    frames: mpsc::Receiver<Vec<u8>>,
}
impl Reader {
    fn start(root: &Path) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                ..PtySize::default()
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(BIN);
        cmd.cwd(root);
        cmd.env_clear();
        for (key, value) in environment(root) {
            cmd.env(key, value);
        }
        cmd.arg("tui");
        let mut output = pair.master.try_clone_reader().unwrap();
        let input = pair.master.take_writer().unwrap();
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let (send, frames) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0; 8192];
            while let Ok(n) = output.read(&mut buffer) {
                if n == 0 || send.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            _pty: pair.master,
            parser: vt100::Parser::new_with_callbacks(
                std::num::NonZeroU16::new(ROWS).unwrap(),
                std::num::NonZeroU16::new(COLS).unwrap(),
                0,
                Input(input),
            ),
            frames,
        }
    }
    fn send(&mut self, keys: &str) {
        self.parser.callbacks_mut().send(keys)
    }
    fn pump(&mut self) {
        if let Ok(bytes) = self.frames.recv_timeout(POLL) {
            self.parser.process(&bytes);
        }
        for bytes in self.frames.try_iter().take(64) {
            self.parser.process(&bytes);
        }
    }
    fn expect(&mut self, expected: &str) {
        let start = Instant::now();
        loop {
            self.pump();
            let screen = self.parser.screen().contents();
            if screen.contains(expected) {
                return;
            }
            assert!(
                start.elapsed() < LIMIT && self.child.try_wait().unwrap().is_none(),
                "missing TUI {expected:?}:\n{screen}"
            );
        }
    }
    fn quit(mut self) {
        self.send("qy");
        let start = Instant::now();
        loop {
            self.pump();
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(status.exit_code(), 0);
                return;
            }
            assert!(start.elapsed() < LIMIT, "PTY reader did not exit");
        }
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn recent(db: &Store, id: i64) -> FetchRecord {
    db.history(id).unwrap().remove(0)
}

#[test]
fn tui_re_retries_only_recorded_failures_respecting_server_and_pause_boundaries() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::create_dir(root.join("data")).unwrap();
    fs::create_dir(root.join("config")).unwrap();
    let origin = format!("http://{}", server.address);
    fs::write(
        root.join("config/config.toml"),
        format!(
            r#"
[refresh]
interval = "5m"
startup = true
[network]
timeout = "1s"
[network.proxy]
mode = "off"
[auth.fixture]
kind = "oauth2"
origins = [{origin:?}]
secret = "env:PERCH_SYNTHETIC_RETRY_OAUTH"
client_id = "perch-test"
token_url = "{origin}/unexpected-token-endpoint"
[backup]
daily = false
"#
        ),
    )
    .unwrap();
    let db_path = root.join("data/perch.db");
    let setup = Store::open(&db_path).unwrap();
    let feeds = FEEDS
        .iter()
        .map(|path| {
            (
                *path,
                setup
                    .add_feed(&Feed {
                        title: format!("source {path}"),
                        url: format!("{origin}/{path}"),
                        auth: (*path == "auth").then(|| "fixture".into()),
                        ..Feed::default()
                    })
                    .unwrap(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let preserved = setup
        .ingest(
            feeds["malformed"],
            &[Entry {
                external_id: Some("previous".into()),
                title: "Existing parser-failure article".into(),
                body: "Preserved body text".into(),
                ..Entry::default()
            }],
            1_750_000_000_000,
        )
        .unwrap()
        .new[0];
    drop(setup);

    run_cli(root, &["update", "--all"], 7);
    run_cli(
        root,
        &["update", "--feed", &feeds["conditional"].to_string()],
        0,
    );
    run_cli(root, &["feed", "pause", &feeds["paused"].to_string()], 0);
    run_cli(root, &["feed", "remove", &feeds["removed"].to_string()], 0);
    let db = Store::reader(&db_path).unwrap();
    let expected_status = [
        ("ok", "200"),
        ("conditional", "304"),
        ("timeout", "failed"),
        ("server-error", "500"),
        ("maintenance", "503"),
        ("auth", "401"),
        ("denied", "403"),
        ("missing", "404"),
        ("gone", "410"),
        ("rate", "429"),
        ("malformed", "failed"),
        ("paused", "500"),
        ("removed", "500"),
    ];
    assert_eq!(server.hits().len(), FEEDS.len() + 1);
    assert!(
        server
            .hits()
            .iter()
            .any(|hit| hit.path == "conditional" && hit.conditional)
    );
    for (name, status) in expected_status {
        let latest = recent(&db, feeds[name]);
        assert_eq!(latest.status, status, "initial history for {name}");
        let feed = db.feed(feeds[name]).unwrap();
        let failures = u32::from(!matches!(name, "ok" | "conditional"));
        assert_eq!(feed.failures, failures, "initial count for {name}");
        match name {
            "maintenance" | "rate" => {
                let floor = if name == "maintenance" {
                    21_600_000
                } else {
                    5_400_000
                };
                assert_eq!(
                    feed.settings["retry_not_before"].as_i64(),
                    Some(latest.at + floor)
                );
                assert!(feed.next_fetch >= latest.at + floor);
                assert!(latest.reason.contains("Retry-After"));
            }
            "denied" | "missing" => {
                assert!(feed.next_fetch >= latest.at + 21_600_000);
                assert!(latest.reason.contains("inaccessible endpoint retry floor"));
            }
            "auth" => {
                assert!(feed.next_fetch >= latest.at + 3_600_000);
                assert!(latest.reason.contains("Credentials required"));
            }
            "timeout" => assert!(latest.reason.contains("timed out")),
            "malformed" => assert!(latest.reason.contains("could not be parsed")),
            "gone" | "paused" => {
                assert!(feed.paused);
                assert_eq!(feed.next_fetch, i64::MAX);
            }
            "removed" => assert!(feed.archived),
            _ => {}
        }
    }
    let initial = server.hits().len();
    // Startup and explicitly requesting the scheduled scope both respect
    // normal failure backoff and pause, unlike the manual retry chord.
    let mut tui = Reader::start(root);
    tui.expect("Retry fixture article");
    tui.send("rd");
    tui.expect("Checked 0 feeds");
    assert_eq!(server.hits().len(), initial);
    tui.send("re");
    tui.expect("Checked 8 feeds");
    let hits = server.hits();
    let mut retried = hits[initial..]
        .iter()
        .map(|hit| hit.path.as_str())
        .collect::<Vec<_>>();
    retried.sort_unstable();
    assert_eq!(retried, RETRIED);
    assert!(
        hits.iter()
            .filter(|hit| hit.path == "auth")
            .all(|hit| hit.expect_auth)
    );
    assert!(
        hits.iter()
            .filter(|hit| hit.path != "auth")
            .all(|hit| !hit.used_auth)
    );
    assert_eq!(hits.iter().filter(|hit| hit.path == "auth").count(), 2);
    for &name in FEEDS {
        let rows = db.history(feeds[name]).unwrap();
        let baseline = if name == "conditional" { 2 } else { 1 };
        assert_eq!(
            rows.len(),
            baseline + usize::from(RETRIED.contains(&name)),
            "history vs wire mismatch for {name}"
        );
    }
    for name in ["timeout", "paused"] {
        let current = db.feed(feeds[name]).unwrap();
        assert_eq!(current.failures, 0);
        assert_eq!(recent(&db, feeds[name]).status, "200");
        assert_eq!(
            current.paused,
            name == "paused",
            "manual success is not resume"
        );
    }
    for name in [
        "server-error",
        "auth",
        "denied",
        "missing",
        "gone",
        "malformed",
    ] {
        assert_eq!(
            db.feed(feeds[name]).unwrap().failures,
            2,
            "failure count for {name}"
        );
    }
    let retired = db.feed(feeds["gone"]).unwrap();
    assert!(retired.paused);
    assert_eq!(retired.next_fetch, i64::MAX);
    assert!(recent(&db, feeds["gone"]).reason.contains("retired"));
    let article = db.article(preserved).unwrap().entry;
    assert_eq!(article.body, "Preserved body text");
    assert_eq!(article.title, "Existing parser-failure article");
    assert_eq!(recent(&db, feeds["malformed"]).added, 0);

    // An explicit resume re-enables a 410 subscription for the scheduler;
    // keep the user-paused subscription paused and observe only the retired URL.
    run_cli(root, &["feed", "resume", &feeds["gone"].to_string()], 0);
    let start = Instant::now();
    while db.history(feeds["gone"]).unwrap().len() != 3 {
        tui.pump();
        assert!(
            start.elapsed() < LIMIT,
            "resumed subscription never became due"
        );
    }
    let after_resume = server.hits();
    assert_eq!(after_resume.len(), hits.len() + 1);
    assert_eq!(after_resume.last().unwrap().path, "gone");
    let recovered = db.feed(feeds["gone"]).unwrap();
    assert!(!recovered.paused && recovered.failures == 0);
    assert_eq!(recent(&db, feeds["gone"]).status, "200");
    assert!(db.feed(feeds["paused"]).unwrap().paused);
    tui.quit();

    // Expire only the two recorded server floors in this throwaway DB.
    // The original 503/429 HTTP responses and attempt timestamps stay intact,
    // as does ordinary failure backoff. No system clock or lengthy sleep.
    let active = ["maintenance", "rate"];
    {
        let writer = Store::open(&db_path).unwrap();
        for (&name, &id) in &feeds {
            let mut feed = writer.feed(id).unwrap();
            if active.contains(&name) {
                feed.settings["retry_not_before"] = (recent(&writer, id).at - 1).into();
            } else {
                feed.archived = true;
            }
            writer.save_feed(&feed).unwrap();
        }
    }
    let baseline = server.hits().len();
    let mut tui = Reader::start(root);
    // A data row for the two recovering feeds only exists after their retry.
    tui.expect("source maintenance");
    tui.send("rd");
    tui.expect("Checked 0 feeds");
    assert_eq!(server.hits().len(), baseline);
    tui.send("re");
    tui.expect("Checked 2 feeds");
    let requests = server.hits();
    let mut selected = requests[baseline..]
        .iter()
        .map(|hit| hit.path.as_str())
        .collect::<Vec<_>>();
    selected.sort_unstable();
    assert_eq!(selected, active);
    for name in active {
        let rows = db.history(feeds[name]).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status, "200");
        assert_eq!(
            rows[1].status,
            if name == "maintenance" { "503" } else { "429" }
        );
        let feed = db.feed(feeds[name]).unwrap();
        assert_eq!(feed.failures, 0);
        assert!(feed.settings.get("retry_not_before").is_none());
    }
    tui.quit();
}
