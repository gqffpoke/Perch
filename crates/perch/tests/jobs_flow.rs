//! Async jobs use the real local IPC server and an isolated, offline reader.
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Output},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_perch");

fn cli(root: &Path, cmd: &[&str]) -> Output {
    cli_binary(Path::new(BIN), root, cmd)
}

fn cli_binary(binary: &Path, root: &Path, cmd: &[&str]) -> Output {
    Command::new(binary)
        .args([
            "--profile",
            "default",
            "--non-interactive",
            "--format",
            "json",
            "--config-dir",
        ])
        .arg(root.join("config"))
        .arg("--data-dir")
        .arg(root.join("data"))
        .args(cmd)
        .current_dir(root)
        .env_remove("PERCH_CACHE_DIR")
        .env_remove("PERCH_STATE_DIR")
        .output()
        .unwrap()
}

fn json(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn run_job(root: &Path, args: &[&str]) -> (Value, Value) {
    let mut request = vec!["job", "start"];
    request.extend(args);
    let accepted = json(cli(root, &request));
    let id = accepted["job_id"].as_u64().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = json(cli(root, &["job", "status", &id]));
        if status["state"] == "succeeded" {
            let result = json(cli(root, &["job", "result", &id]));
            return (status, result);
        }
        assert!(
            matches!(status["state"].as_str(), Some("queued" | "running"))
                && Instant::now() < deadline,
            "{status}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

struct TerminalInput(Box<dyn Write + Send>);
impl TerminalInput {
    fn send(&mut self, text: &str) {
        self.0.write_all(text.as_bytes()).unwrap();
        self.0.flush().unwrap();
    }
}
impl vt100::Callbacks for TerminalInput {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        options: &[&[u16]],
        c: char,
    ) {
        if c == 'n' && i1.is_none() && i2.is_none() && options == [&[6]] {
            let (row, col) = screen.cursor_position();
            self.send(&format!("\x1b[{};{}R", row + 1, col + 1));
        }
    }
}

struct Terminal {
    child: Box<dyn Child + Send + Sync>,
    input: vt100::Parser<TerminalInput>,
    frames: mpsc::Receiver<Vec<u8>>,
    _master: Box<dyn MasterPty + Send>,
    spawn_ns: u64,
}

fn wall_ns() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .try_into()
        .unwrap()
}
impl Terminal {
    fn start(binary: &Path, root: &Path) -> Self {
        Self::start_observed(binary, root, None)
    }

    fn start_observed(binary: &Path, root: &Path, probe: Option<&Path>) -> Self {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 38,
                cols: 120,
                ..Default::default()
            })
            .unwrap();
        let mut command = CommandBuilder::new(binary);
        command.cwd(root);
        command.env_clear();
        command.env("TERM", "xterm-256color");
        command.env("HOME", root);
        command.env("USERPROFILE", root);
        command.env("LOCALAPPDATA", root);
        command.env("PERCH_CONFIG_DIR", root.join("config"));
        command.env("PERCH_DATA_DIR", root.join("data"));
        command.env("PERCH_PROFILE", "default");
        if let Some(path) = probe {
            command.env("PERCH_STARTUP_TIMINGS", path);
        }
        for name in [
            "SystemRoot",
            "WINDIR",
            "PATH",
            "TEMP",
            "TMP",
            "LLVM_PROFILE_FILE",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut output = pty.master.try_clone_reader().unwrap();
        let input = pty.master.take_writer().unwrap();
        let spawn_ns = wall_ns();
        let child = pty.slave.spawn_command(command).unwrap();
        drop(pty.slave);
        let (sender, frames) = mpsc::sync_channel(64);
        thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n) = output.read(&mut buf) {
                if n == 0 || sender.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input: vt100::Parser::new_with_callbacks(38, 120, 0, TerminalInput(input)),
            frames,
            _master: pty.master,
            spawn_ns,
        }
    }

    fn pump(&mut self, wait: Duration) {
        if let Ok(frame) = self.frames.recv_timeout(wait) {
            self.input.process(&frame);
        }
        for frame in self.frames.try_iter().take(64) {
            self.input.process(&frame);
        }
    }

    fn ready(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            self.pump(Duration::from_millis(20));
            if self.input.screen().contents().contains("All Unread") {
                return;
            }
            assert!(
                Instant::now() < deadline && self.child.try_wait().unwrap().is_none(),
                "reader did not start: {}",
                self.input.screen().contents()
            );
        }
    }

    fn quit(&mut self) -> Duration {
        let start = Instant::now();
        self.input.callbacks_mut().send("q");
        let status = loop {
            self.pump(Duration::from_millis(5));
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "reader did not exit"
            );
        };
        assert!(status.success(), "{status}");
        start.elapsed()
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        if self.child.try_wait().is_ok_and(|v| v.is_none()) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn bounded_background_jobs_and_exclusive_commands() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("data");
    let config = root.join("config");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&config).unwrap();
    fs::write(config.join("config.toml"), "[general]\noffline = true\n").unwrap();
    let db = perch_storage::Store::open(data.join("perch.db")).unwrap();
    db.check().unwrap();
    drop(db);
    let opml = r#"<opml version="2.0"><head><title>Job tests</title></head><body><outline text="Test" xmlUrl="https://jobs.invalid/rss" /></body></opml>"#;
    fs::write(root.join("sample.opml"), opml).unwrap();
    fs::write(root.join("part.opml"), r#"<opml version="2.0"><head><title>Partial</title></head><body><outline text="Good" xmlUrl="https://jobs.invalid/valid"/><outline text="Invalid" xmlUrl="file:///missing"/></body></opml>"#).unwrap();

    assert_eq!(
        cli(root, &["job", "start", "integrity"]).status.code(),
        Some(8),
        "there is no host to queue a job"
    );

    let mut terminal = Terminal::start(Path::new(BIN), root);
    terminal.ready();
    let result = std::panic::catch_unwind(|| {
        let (status, imported) = run_job(root, &["import", "sample.opml"]);
        assert_eq!(status["complete"], 1);
        assert_eq!(imported["added"], 1);
        let queued = json(cli(root, &["job", "start", "import", "part.opml"]));
        let id = queued["job_id"].as_u64().unwrap().to_string();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = json(cli(root, &["job", "status", &id]));
            if status["state"] == "partial" {
                break;
            }
            assert!(
                Instant::now() < deadline
                    && matches!(status["state"].as_str(), Some("queued" | "running")),
                "{status}"
            );
            thread::sleep(Duration::from_millis(15));
        }
        let partial = cli(root, &["job", "result", &id]);
        assert_eq!(partial.status.code(), Some(7));
        let data: Value = serde_json::from_slice(&partial.stdout).unwrap();
        assert_eq!(data["added"], 1);
        assert_eq!(data["skipped"], 1);
        let (_, searched) = run_job(root, &["search", "title:missing", "--count"]);
        assert_eq!(searched["count"], 0);
        let (_, rules) = run_job(root, &["rule-apply", "--yes"]);
        assert_eq!(rules["changed"], 0);
        let (_, checked) = run_job(root, &["integrity"]);
        assert_eq!(checked["integrity"], "ok");
        let (_, backup) = run_job(root, &["backup", "job-backup.db"]);
        assert!(
            backup["backup"]
                .as_str()
                .is_some_and(|n| n.ends_with("job-backup.db"))
        );
        let archive = root.join("job-backup.db");
        assert!(archive.is_file());
        let saved_len = archive.metadata().unwrap().len();
        let second = json(cli(root, &["job", "start", "backup", "job-backup.db"]));
        let second = second["job_id"].as_u64().unwrap().to_string();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = json(cli(root, &["job", "status", &second]));
            if status["state"] == "failed" {
                break;
            }
            assert!(
                Instant::now() < deadline
                    && matches!(status["state"].as_str(), Some("queued" | "running")),
                "{status}"
            );
            thread::sleep(Duration::from_millis(15));
        }
        let operation = cli(root, &["job", "result", &second]);
        assert!(!operation.status.success());
        assert!(String::from_utf8_lossy(&operation.stderr).contains("already exists"));
        assert_eq!(archive.metadata().unwrap().len(), saved_len);
        assert_eq!(
            cli(root, &["job", "start", "search", "title:missing"])
                .status
                .code(),
            Some(2)
        );
        let (_, valid) = run_job(root, &["search", "title:missing", "--limit", "25"]);
        assert_eq!(valid, serde_json::json!([]));
        assert_eq!(
            cli(root, &["database", "rebuild-search"]).status.code(),
            Some(8)
        );
        assert_eq!(
            cli(root, &["backup", "restore", "job-backup.db", "--yes"])
                .status
                .code(),
            Some(8)
        );
        assert_eq!(
            cli(root, &["job", "start", "rule-apply"]).status.code(),
            Some(2)
        );
        assert_eq!(cli(root, &["import", "data"]).status.code(), Some(2));
        #[cfg(unix)]
        {
            // No writer ever enters this pipe. Import must reject it rather
            // than block the only heavy worker or block reader shutdown.
            assert!(
                Command::new("mkfifo")
                    .arg(root.join("never.opml"))
                    .status()
                    .unwrap()
                    .success()
            );
            let accepted = json(cli(root, &["job", "start", "import", "never.opml"]));
            let id = accepted["job_id"].as_u64().unwrap().to_string();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let status = json(cli(root, &["job", "status", &id]));
                if status["state"] == "failed" {
                    break;
                }
                assert!(Instant::now() < deadline, "{status}");
                thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(cli(root, &["job", "result", &id]).status.code(), Some(2));
            let (_, check) = run_job(root, &["integrity"]);
            assert_eq!(check["integrity"], "ok");
        }
    });
    terminal.quit();
    result.unwrap();
}

#[derive(Debug)]
struct ResourceSample {
    cpu_seconds: f64,
    rss_bytes: u64,
    peak_bytes: u64,
    threads: u64,
    handles: u64,
}

#[cfg(windows)]
fn resources(pid: u32) -> ResourceSample {
    let code = format!(
        "$p=Get-Process -Id {pid} -ErrorAction Stop; Write-Output @($p.TotalProcessorTime.Ticks,$p.WorkingSet64,$p.PeakWorkingSet64,$p.Threads.Count,$p.HandleCount)"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &code])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let fields: Vec<u64> = text
        .split_whitespace()
        .map(|line| line.parse().unwrap())
        .collect();
    ResourceSample {
        cpu_seconds: fields[0] as f64 / 10_000_000.0,
        rss_bytes: fields[1],
        peak_bytes: fields[2],
        threads: fields[3],
        handles: fields[4],
    }
}

#[cfg(unix)]
fn resources(pid: u32) -> ResourceSample {
    let root = Path::new("/proc").join(pid.to_string());
    let stat = fs::read_to_string(root.join("stat")).unwrap();
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    let clock = Command::new("getconf").arg("CLK_TCK").output().unwrap();
    let divisor: f64 = String::from_utf8(clock.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let cpu = fields[11].parse::<f64>().unwrap() + fields[12].parse::<f64>().unwrap();
    let status = fs::read_to_string(root.join("status")).unwrap();
    let value = |key| {
        status
            .lines()
            .find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|n| n.parse::<u64>().ok())
            })
            .unwrap()
    };
    ResourceSample {
        cpu_seconds: cpu / divisor,
        rss_bytes: value("VmRSS:") * 1024,
        peak_bytes: value("VmHWM:") * 1024,
        threads: value("Threads:"),
        handles: fs::read_dir(root.join("fd")).unwrap().count() as u64,
    }
}

fn resource_window(terminal: &mut Terminal, label: &str, seconds: u64) {
    let pid = terminal.child.process_id().unwrap();
    let start = Instant::now();
    let first = resources(pid);
    while start.elapsed() < Duration::from_secs(seconds) {
        terminal.pump(Duration::from_millis(100));
    }
    let last = resources(pid);
    let duration = start.elapsed().as_secs_f64();
    let percent = (last.cpu_seconds - first.cpu_seconds) / duration * 100.0;
    println!(
        "{label}: window_s={duration:.3} single_cpu_percent={percent:.5} rss_begin={} rss_end={} rss_peak={} threads={}->{} handles/fds={}->{}",
        first.rss_bytes,
        last.rss_bytes,
        last.peak_bytes,
        first.threads,
        last.threads,
        first.handles,
        last.handles
    );
}

#[test]
#[ignore = "isolated native runtime observation; samples idle/wait and network shutdown over real time"]
fn release_idle_wait_and_network_shutdown() {
    use std::net::TcpListener;
    let binary = std::env::var_os("PERCH_RUNTIME_RELEASE")
        .map(std::path::PathBuf::from)
        .unwrap();
    let binary = binary.canonicalize().unwrap();
    let seconds = std::env::var("PERCH_RUNTIME_SECONDS")
        .ok()
        .and_then(|x| x.parse::<u64>().ok())
        .unwrap_or(90);
    assert!((10..=300).contains(&seconds));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    fs::create_dir(path.join("data")).unwrap();
    fs::create_dir(path.join("config")).unwrap();
    fs::write(
        path.join("config/config.toml"),
        format!("[general]\nremember_ui=false\n[refresh]\nstartup=false\ninterval='manual'\n[network]\ntimeout='{}s'\n[network.proxy]\nmode='off'\n[notifications]\nenabled=false\n", seconds + 20),
    ).unwrap();
    let db = perch_storage::Store::open(path.join("data/perch.db")).unwrap();
    let id = db
        .add_feed(&perch_storage::Feed {
            title: "Synthetic wait server".into(),
            url: format!("http://{}/queue", listener.local_addr().unwrap()),
            ..Default::default()
        })
        .unwrap()
        .to_string();
    drop(db);
    let mut terminal = Terminal::start(&binary, path);
    terminal.ready();
    for _ in 0..10 {
        terminal.pump(Duration::from_millis(100));
    }
    resource_window(&mut terminal, "idle", seconds);

    let accepted = json(cli_binary(
        &binary,
        path,
        &["update", "--background", "--force", "--feed", &id],
    ));
    assert!(accepted["job_id"].is_number());
    let deadline = Instant::now() + Duration::from_secs(10);
    let stream = loop {
        if let Ok((stream, _)) = listener.accept() {
            stream.set_nonblocking(false).unwrap();
            break stream;
        }
        assert!(
            Instant::now() < deadline,
            "synthetic transfer did not start"
        );
        terminal.pump(Duration::from_millis(10));
    };
    // Intentionally never answer the connection. The ordinary app shutdown
    // must not wait for the network timeout while this local socket is open.
    resource_window(&mut terminal, "waiting-http", seconds);
    println!(
        "network_shutdown_ms={:.3}",
        terminal.quit().as_secs_f64() * 1000.0
    );
    drop(stream);
    let db = perch_storage::Store::reader(path.join("data/perch.db")).unwrap();
    db.check().unwrap();
    drop(db);
    let mut quiet = Terminal::start(&binary, path);
    quiet.ready();
    println!(
        "normal_shutdown_ms={:.3}",
        quiet.quit().as_secs_f64() * 1000.0
    );
}

#[test]
#[ignore = "uses separately marked synthetic v4 corpora and private cache-cold DB copies"]
fn release_cold_database_first_frame() {
    let binary = std::env::var_os("PERCH_RUNTIME_RELEASE")
        .map(std::path::PathBuf::from)
        .unwrap()
        .canonicalize()
        .unwrap();
    let corpora = std::env::var_os("PERCH_RUNTIME_CORPORA")
        .map(std::path::PathBuf::from)
        .unwrap()
        .canonicalize()
        .unwrap();
    let repeats = std::env::var("PERCH_RUNTIME_COLD_REPEATS")
        .ok()
        .and_then(|x| x.parse::<u32>().ok())
        .unwrap_or(2);
    assert!((1..=5).contains(&repeats));
    for (size, unread) in [(300000, 30000), (1000000, 100000)] {
        let source = corpora.join(size.to_string());
        assert!(source.join("PERCH-SYNTHETIC").is_file());
        assert!(source.join("perch.db").metadata().unwrap().len() > 500_000_000);
        assert!(
            source
                .join("perch.db-wal")
                .metadata()
                .map_or(true, |m| m.len() == 0)
        );
        // Replay from immutable, private, per-run working files. Do not evict
        // global cache or modify the source corpus.
        let scratch = corpora.parent().unwrap();
        #[cfg(unix)]
        let reusable = tempfile::Builder::new()
            .prefix("perch-cold-source-")
            .tempdir_in(scratch)
            .unwrap();
        #[cfg(unix)]
        fs::copy(source.join("perch.db"), reusable.path().join("perch.db")).unwrap();
        for sample in 1..=repeats {
            let root = tempfile::Builder::new()
                .prefix("perch-cold-")
                .tempdir_in(scratch)
                .unwrap();
            let profile = root.path();
            let data = profile.join("data");
            let config = profile.join("config");
            fs::create_dir(&data).unwrap();
            fs::create_dir(&config).unwrap();
            fs::write(
                config.join("config.toml"),
                "[general]\noffline=true\nremember_ui=false\n[backup]\ndaily=false\n[refresh]\nstartup=false\n",
            ).unwrap();
            #[cfg(windows)]
            {
                let robocopy_path = |path: &Path| {
                    // Robocopy appends a separator to the source and does
                    // not handle Rust's verbatim local-disk path reliably.
                    let path = path.to_str().expect("local fixture path");
                    path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
                };
                let outcome = Command::new("robocopy.exe")
                    .arg(robocopy_path(&source))
                    .arg(robocopy_path(&data))
                    .args(["perch.db", "/J", "/R:0", "/W:0", "/NJH", "/NJS", "/NP"])
                    .output()
                    .unwrap();
                assert!(
                    outcome.status.code().is_some_and(|code| code < 8),
                    "{}",
                    String::from_utf8_lossy(&outcome.stdout)
                );
            }
            #[cfg(unix)]
            {
                fs::rename(reusable.path().join("perch.db"), data.join("perch.db")).unwrap();
                let evict = Command::new("python3")
                    .args(["-c", "import os,sys; f=os.open(sys.argv[1],os.O_RDONLY); os.fsync(f); os.posix_fadvise(f,0,0,os.POSIX_FADV_DONTNEED); os.close(f)"])
                    .arg(data.join("perch.db")).status().unwrap();
                assert!(evict.success());
            }
            probe_launch(
                &binary,
                profile,
                size,
                unread,
                sample,
                "database_cache_cold",
            );
            if sample == repeats {
                let warm = std::env::var("PERCH_RUNTIME_WARM_REPEATS")
                    .ok()
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(0);
                assert!(warm <= 20);
                for sample in 1..=warm {
                    probe_launch(
                        &binary,
                        profile,
                        size,
                        unread,
                        sample,
                        "database_cache_warm",
                    );
                }
            }
            #[cfg(unix)]
            fs::rename(data.join("perch.db"), reusable.path().join("perch.db")).unwrap();
        }
    }
}

fn probe_launch(
    binary: &Path,
    profile: &Path,
    size: usize,
    unread: usize,
    sample: u32,
    kind: &str,
) {
    let trace = profile.join(format!("{kind}-startup-{sample}.json"));
    let observe = std::env::var_os("PERCH_RUNTIME_STARTUP_TRACE").is_some();
    let start = Instant::now();
    let mut reader = Terminal::start_observed(binary, profile, observe.then_some(trace.as_path()));
    let rank = format!("1/{unread}");
    let deadline = std::time::Duration::from_secs(70);
    let mut first = None;
    let complete = loop {
        reader.pump(Duration::from_millis(5));
        let shown = reader.input.screen().contents();
        let now = start.elapsed();
        if first.is_none() && shown.contains("All Unread") && shown.contains("Daily") {
            first = Some((now, wall_ns()));
        }
        if shown.contains(&rank) {
            break now;
        }
        assert!(
            now < deadline && reader.child.try_wait().unwrap().is_none(),
            "cold first page not shown: {shown}"
        );
    };
    let (first, observed_ns) = first.expect("fixture article must render before final count");
    println!(
        "{kind} articles={size} sample={sample} first_page_ms={:.3} count_ready_ms={:.3}",
        first.as_secs_f64() * 1000.0,
        complete.as_secs_f64() * 1000.0
    );
    reader.quit();
    if observe {
        let trace: serde_json::Value = serde_json::from_slice(&fs::read(trace).unwrap()).unwrap();
        let entry_ns = trace["entry_epoch_ns"].as_u64().unwrap();
        let traces = trace["events"].as_array().unwrap();
        let rust_to_observed = observed_ns.saturating_sub(entry_ns);
        println!(
            "startup_span kind={kind} articles={size} sample={sample} {}",
            serde_json::json!({
                "spawn_to_rust_ns": entry_ns.saturating_sub(reader.spawn_ns),
                "rust_to_observed_ns": rust_to_observed,
                "events": traces,
            })
        );
    }
}

#[test]
fn phase5_real_background_update_cancels_queued_and_running_work() {
    use std::net::TcpListener;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("data");
    let config = root.join("config");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "[network.proxy]\nmode = \"off\"\n",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let db = perch_storage::Store::open(data.join("perch.db")).unwrap();
    let uid = db
        .add_feed(&perch_storage::Feed {
            url: format!("http://{}/hold.xml", listener.local_addr().unwrap()),
            title: "Held loopback".into(),
            // The periodic scheduler ignores it; only explicit one-feed updates
            // can reach the loopback listener during this test.
            paused: true,
            ..Default::default()
        })
        .unwrap()
        .to_string();
    drop(db);
    let mut terminal = Terminal::start(Path::new(BIN), root);
    terminal.ready();
    let submit = || {
        let accepted = json(cli(root, &["update", "--feed", &uid, "--background"]));
        assert_eq!(accepted["state"], "accepted");
        accepted["job_id"].to_string()
    };
    let active = submit();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("No request for held update: {e}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut header = Vec::new();
    let mut byte = [0; 1];
    while !header.ends_with(b"\r\n\r\n") && header.len() < 8192 {
        stream.read_exact(&mut byte).unwrap();
        header.push(byte[0]);
    }
    assert!(header.starts_with(b"GET /hold.xml "), "{header:?}");
    // Do not send a response. A second update must remain behind the gate.
    assert_eq!(
        json(cli(root, &["job", "status", &active]))["state"],
        "running"
    );
    let queued = submit();
    let until = |id: &str, expected: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let status = json(cli(root, &["job", "status", id]));
            if status["state"] == expected {
                return status;
            }
            assert!(
                Instant::now() < end
                    && matches!(status["state"].as_str(), Some("queued" | "running")),
                "{status}"
            );
            thread::sleep(Duration::from_millis(15));
        }
    };
    until(&queued, "queued");
    assert_eq!(
        cli(root, &["job", "result", &queued]).status.code(),
        Some(8)
    );
    assert_eq!(
        json(cli(root, &["job", "cancel", &queued]))["cancel_requested"],
        true
    );
    assert_eq!(until(&queued, "cancelled")["exit_code"], 7);
    assert_eq!(
        json(cli(root, &["job", "cancel", &active]))["cancel_requested"],
        true
    );
    assert_eq!(until(&active, "cancelled")["exit_code"], 7);
    for id in [&queued, &active] {
        let result = cli(root, &["job", "result", id]);
        assert_eq!(result.status.code(), Some(7));
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains("cancelled"));
        assert_eq!(
            json(cli(root, &["job", "cancel", id]))["cancel_requested"],
            false
        );
    }
    assert_eq!(
        json(cli(root, &["job", "list"])).as_array().unwrap().len(),
        2
    );
    assert_eq!(
        json(cli(root, &["feed", "show", &uid, "--history"])),
        serde_json::json!([])
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    terminal.quit();
    assert!(!perch_platform::ProfileLock::is_owned(&data).unwrap());
    assert_eq!(json(cli(root, &["database", "check"]))["integrity"], "ok");
}

#[test]
fn phase5_oversize_ipc_list_is_refused_without_losing_the_reader() {
    const ROWS: usize = 10_001;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("data");
    let config = root.join("config");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&config).unwrap();
    fs::write(config.join("config.toml"), "[general]\noffline = true\n").unwrap();
    let db = perch_storage::Store::open(data.join("perch.db")).unwrap();
    let feed = db
        .add_feed(&perch_storage::Feed {
            url: "https://phase5.invalid/many".into(),
            ..Default::default()
        })
        .unwrap();
    let entries: Vec<_> = (0..ROWS)
        .map(|i| perch_storage::Entry {
            external_id: Some(format!("row-{i:05}")),
            title: format!("記事 {i:05}"),
            url: format!("https://phase5.invalid/many/{i:05}"),
            ..Default::default()
        })
        .collect();
    assert_eq!(
        db.ingest(feed, &entries, 1_799_000_000_000)
            .unwrap()
            .new
            .len(),
        ROWS
    );
    let wide: Vec<_> = (0..160)
        .map(|i| perch_storage::Entry {
            external_id: Some(format!("wide-{i:03}")),
            title: format!("WideCase {i:03} {}", "界".repeat(10_000)),
            url: format!("https://phase5.invalid/wide/{i:03}"),
            ..Default::default()
        })
        .collect();
    assert_eq!(
        db.ingest(feed, &wide, 1_798_000_000_000).unwrap().new.len(),
        160
    );
    drop(db);
    drop(entries);
    drop(wide);
    let mut terminal = Terminal::start(Path::new(BIN), root);
    terminal.ready();
    for command in [
        &["search"][..],
        &["article", "list", "--limit", "20000"][..],
    ] {
        let too_large = cli(root, command);
        assert_eq!(too_large.status.code(), Some(2));
        assert!(too_large.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&too_large.stderr);
        assert!(
            stderr.contains("--limit") && stderr.contains("--count"),
            "{stderr}"
        );
    }
    let count = json(cli(root, &["search", "--count"]));
    assert_eq!(count["count"], ROWS + 160);
    let byte_limit = cli(root, &["search", "title:WideCase", "--limit", "160"]);
    assert_eq!(byte_limit.status.code(), Some(2));
    assert!(byte_limit.stdout.is_empty());
    assert!(String::from_utf8_lossy(&byte_limit.stderr).contains("4 MiB metadata"));
    assert_eq!(
        json(cli(root, &["search", "title:WideCase", "--count"]))["count"],
        160
    );
    let rows = json(cli(root, &["article", "list", "--limit", "3"]));
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["title"], "記事 10000");
    let narrow = json(cli(root, &["search", "title:10000", "--limit", "20000"]));
    assert_eq!(
        narrow.as_array().unwrap().len(),
        1,
        "only matched rows count toward the guard"
    );
    terminal.quit();
    assert_eq!(
        json(cli(root, &["search", "title:記事"]))
            .as_array()
            .unwrap()
            .len(),
        ROWS,
        "standalone output remains unlimited"
    );
}
