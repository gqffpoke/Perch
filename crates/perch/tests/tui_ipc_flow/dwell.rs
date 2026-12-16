//! Process-level dwell contract. Uses the same real terminal, IPC and reader
//! executable as the other scenarios. Precise boundaries are tested in the
//! single-owner state machine; only these end-to-end tests wait for real time.
use super::*;
use process_resources::resources;

fn fixture(binary: &Path, settings: Option<&str>) -> Profile {
    let mut profile = Profile::with_config(settings);
    profile.binary = binary.to_path_buf();
    profile
}

fn passive(reader: &mut Reader, duration: Duration) {
    let until = Instant::now() + duration;
    while Instant::now() < until {
        // Drain output without sending keys, requesting refreshes or doing IPC.
        reader.process();
        assert!(reader.child.try_wait().unwrap().is_none());
    }
}

fn settings(profile: &Profile, args: &[&str]) -> toml::Value {
    let out = profile.cli(args, 0);
    toml::from_str(std::str::from_utf8(&out.stdout).unwrap()).unwrap()
}

fn article(profile: &Profile, id: &str) -> Value {
    let article = profile.json(&["article", "show", id]);
    assert!(article.get("read_at").is_some(), "{article}");
    article
}

// Check physical columns in one fully rendered frame. Terminal wrap flags may
// concatenate rows in Screen::contents(), especially on ConPTY.
fn assert_second_frame(reader: &mut Reader, read: bool) -> u64 {
    let (prefix, total, folder, feed) = if read {
        ("> ", 7, 3, 1)
    } else {
        (">●", 8, 4, 2)
    };
    let start = Instant::now();
    loop {
        reader.process();
        let screen = reader.parser.screen();
        let rows: Vec<_> = screen.rows(0, COLS).collect();
        let badge = |title: &str, expected: u64| {
            screen.rows(0, COLS / 5).any(|line| {
                line.contains(title)
                    && line.split_whitespace().last() == Some(expected.to_string().as_str())
            })
        };
        if rows[0].contains("2/8")
            && rows[2].contains(prefix)
            && rows[2].contains("Rust と日本語")
            && rows[3].contains("●★")
            && rows[3].contains("Books to read in winter")
            && badge("All Unread", total)
            && badge("Development", folder)
            && badge("Rust Journal", feed)
            && rows.iter().any(|s| s.contains(&format!("{total} unread")))
        {
            return total;
        }
        assert!(
            start.elapsed() < TIMEOUT,
            "selected row, counts or stable membership disagree (read={read}):\n{}",
            screen.contents()
        );
    }
}

fn assert_second(reader: &mut Reader, profile: &Profile, read: bool) {
    let total = assert_second_frame(reader, read);
    assert_eq!(
        article(profile, &profile.older)["read_at"].is_string(),
        read
    );
    assert_eq!(profile.json(&["unread"])["unread"], total);
    assert!(article(profile, &profile.newest)["read_at"].is_null());
}

#[test]
fn no_config_default_dwell_cancels_on_m_and_rearms_only_after_moving() {
    default_case(Path::new(BIN));
}

fn default_case(binary: &Path) {
    // All feeds in the test DB are paused; no config file or dwell-specific
    // command-line options. No external profile or notification destination.
    let profile = fixture(binary, None);
    assert!(!profile.root.path().join("config/config.toml").exists());
    for mode in ["--defaults", "--effective"] {
        let cfg = settings(&profile, &["config", "show", mode]);
        let list = &cfg["ui"]["articles"];
        assert_eq!(list["auto_mark_read"].as_bool(), Some(true));
        assert_eq!(list["auto_mark_read_delay"].as_str(), Some("3s"));
    }
    let mut reader = Reader::start(&profile, &["tui"]);
    reader.expect("Light on the river");
    reader.expect_rank(1, 8);
    // Startup's restored/default cursor is not an intentional selection. Wait
    // past the full delay while the initial sidebar badges load independently.
    passive(&mut reader, Duration::from_millis(3250));
    assert!(article(&profile, &profile.newest)["read_at"].is_null());
    assert_eq!(profile.json(&["unread"])["unread"], 8);
    let started = Instant::now();
    reader.send("j");
    reader.expect_rank(2, 8);
    passive(&mut reader, Duration::from_millis(1000));
    // Only one external process in the pre-deadline interval: three separate
    // CLI invocations could straddle the boundary on a loaded build machine.
    assert_second_frame(&mut reader, false);
    let observed = started.elapsed();
    assert!(
        observed < Duration::from_secs(3),
        "late observer {observed:?}"
    );
    assert!(article(&profile, &profile.older)["read_at"].is_null());
    // No input or IPC drives the deadline. Observe the committed screen first.
    reader.expect("7 unread");
    assert!(started.elapsed() >= Duration::from_secs(3));
    assert_second(&mut reader, &profile, true);
    reader.send("m");
    assert_second(&mut reader, &profile, false);
    passive(&mut reader, Duration::from_millis(3250));
    assert_second(&mut reader, &profile, false);

    reader.send("k");
    reader.expect_rank(1, 8);
    let restarted = Instant::now();
    reader.send("j");
    reader.expect_rank(2, 8);
    reader.expect("7 unread");
    assert!(restarted.elapsed() >= Duration::from_secs(3));
    assert_second(&mut reader, &profile, true);
    let read_at = article(&profile, &profile.older)["read_at"].clone();
    reader.quit();
    profile.wait_available();
    let mut reopened = Reader::start(&profile, &[]);
    reopened.expect("7 unread");
    reopened.expect_rank(1, 7);
    assert_eq!(article(&profile, &profile.older)["read_at"], read_at);
    assert!(article(&profile, &profile.newest)["read_at"].is_null());
    reopened.quit();
}

#[test]
fn disabled_then_short_mouse_dwell_through_settings_and_ipc() {
    settings_case(Path::new(BIN));
}

fn settings_case(binary: &Path) {
    let profile = fixture(
        binary,
        Some(
            "[general]\noffline=true\n[ui.articles]\nauto_mark_read=false\nauto_mark_read_delay='500ms'\n",
        ),
    );
    for args in [
        &["config", "show"][..],
        &["config", "show", "--effective"],
        &["config", "show", "--diff"],
    ] {
        let cfg = settings(&profile, args);
        let list = &cfg["ui"]["articles"];
        assert_eq!(list["auto_mark_read"].as_bool(), Some(false));
        assert_eq!(list["auto_mark_read_delay"].as_str(), Some("500ms"));
    }
    assert_eq!(profile.json(&["config", "validate"])["valid"], true);
    let mut reader = Reader::start(&profile, &[]);
    reader.expect_rank(1, 8);
    reader.send("j");
    reader.expect_rank(2, 8);
    passive(&mut reader, Duration::from_millis(850));
    assert_second(&mut reader, &profile, false);

    // Exercise the actual Settings panel and its confirmation path. The
    // observer below must see the committed setting, not just the file edit.
    reader.send(",");
    reader.expect("Active configuration generation");
    reader.send("e");
    reader.expect("Setting (path=value)");
    reader.send("ui.articles.auto_mark_read=true\r");
    reader.expect("Save setting?");
    reader.send("y");
    reader.expect("Settings reloaded");
    let file = fs::read_to_string(profile.root.path().join("config/config.toml")).unwrap();
    let saved: toml::Value = toml::from_str(&file).unwrap();
    assert_eq!(
        saved["ui"]["articles"]["auto_mark_read"].as_bool(),
        Some(true)
    );
    assert_eq!(
        saved["ui"]["articles"]["auto_mark_read_delay"].as_str(),
        Some("500ms")
    );
    let cfg = settings(&profile, &["config", "show", "--effective"]);
    assert_eq!(
        cfg["ui"]["articles"]["auto_mark_read"].as_bool(),
        Some(true),
        "Settings announced reload before IPC observed the saved file: {file}"
    );
    assert_eq!(
        cfg["ui"]["articles"]["auto_mark_read_delay"].as_str(),
        Some("500ms")
    );
    reader.send("k");
    reader.expect_rank(1, 8);
    let selected = Instant::now();
    // SGR left button press and release inside the second article row.
    reader.send("\x1b[<0;41;3M\x1b[<0;41;3m");
    reader.expect_rank(2, 8);
    let ranked = selected.elapsed();
    // The three-second Settings toast temporarily replaces the status line.
    // Time the committed row and global sidebar badge, not toast expiration.
    loop {
        let screen = reader.parser.screen();
        let row_read = screen
            .rows(COLS / 5 + 1, 61)
            .nth(2)
            .is_some_and(|line| line.starts_with("> ") && line.contains("Rust と日本語"));
        let badge = screen
            .rows(0, COLS / 5)
            .any(|line| line.contains("All Unread") && line.split_whitespace().last() == Some("7"));
        if row_read && badge {
            break;
        }
        assert!(selected.elapsed() < TIMEOUT, "{}", screen.contents());
        reader.process();
    }
    let elapsed = selected.elapsed();
    assert!(
        (Duration::from_millis(500)..Duration::from_secs(3)).contains(&elapsed),
        "click to selected: {ranked:?}, to committed row and badge: {elapsed:?}"
    );
    // After the toast, require the actual status count plus all hierarchy
    // badges, frozen membership, and the independently queried CLI state.
    assert_second(&mut reader, &profile, true);
    reader.quit();
}

#[test]
fn invalid_dwell_reload_cannot_replace_last_valid_settings() {
    reload_case(Path::new(BIN));
}

fn reload_case(binary: &Path) {
    let profile = fixture(
        binary,
        Some("[general]\noffline=true\n[ui.articles]\nauto_mark_read_delay='400ms'\n"),
    );
    let mut reader = Reader::start(&profile, &[]);
    reader.expect_rank(1, 8);
    let generation = profile.json(&["doctor"])["configuration_generation"].clone();
    let path = profile.root.path().join("config/config.toml");
    fs::write(
        &path,
        "[general]\noffline=true\n[ui.articles]\nauto_mark_read=false\nauto_mark_read_delay='0ms'\n",
    ).unwrap();
    let start = Instant::now();
    loop {
        reader.process();
        let now = profile.json(&["doctor"]);
        if now["configuration_error"].is_string() {
            assert_eq!(now["configuration_generation"], generation);
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "{now}");
    }
    profile.cli(&["config", "validate"], 3);
    let cfg = settings(&profile, &["config", "show", "--effective"]);
    assert_eq!(
        cfg["ui"]["articles"]["auto_mark_read"].as_bool(),
        Some(true)
    );
    assert_eq!(
        cfg["ui"]["articles"]["auto_mark_read_delay"].as_str(),
        Some("400ms")
    );
    reader.send("j");
    reader.expect_rank(2, 8);
    reader.expect("7 unread");
    assert_second(&mut reader, &profile, true);

    fs::write(
        path,
        "[general]\noffline=true\n[ui.articles]\nauto_mark_read=false\nauto_mark_read_delay='400ms'\n",
    ).unwrap();
    reader.expect("Settings reloaded");
    let cfg = settings(&profile, &["config", "show", "--effective"]);
    assert_eq!(
        cfg["ui"]["articles"]["auto_mark_read"].as_bool(),
        Some(false)
    );
    reader.send("k");
    reader.expect_rank(1, 8);
    passive(&mut reader, Duration::from_millis(750));
    assert!(article(&profile, &profile.newest)["read_at"].is_null());
    assert_eq!(profile.json(&["unread"])["unread"], 7);
    reader.quit();
}

#[test]
fn short_dwell_never_writes_in_read_only_mode() {
    read_only_case(Path::new(BIN));
}

fn read_only_case(binary: &Path) {
    let profile = fixture(
        binary,
        Some("[general]\noffline=true\n[ui.articles]\nauto_mark_read_delay='200ms'\n"),
    );
    let mut reader = Reader::start(&profile, &["--read-only", "tui"]);
    reader.expect_rank(1, 8);
    reader.send("j");
    reader.expect_rank(2, 8);
    passive(&mut reader, Duration::from_millis(650));
    assert_second(&mut reader, &profile, false);
    reader.quit();
}

#[test]
fn archived_only_dwell_keeps_global_badge_and_status_stable() {
    archived_case(Path::new(BIN));
}

fn archived_case(binary: &Path) {
    let profile = fixture(
        binary,
        Some("[general]\noffline=true\n[ui.articles]\nauto_mark_read_delay='500ms'\n"),
    );
    let db = Store::open(profile.data().join("perch.db")).unwrap();
    let journal = db
        .feeds()
        .unwrap()
        .into_iter()
        .find(|f| f.title == "Rust Journal")
        .unwrap();
    db.remove_feed(journal.id, false).unwrap();
    drop(db);
    let mut reader = Reader::start(&profile, &[]);
    reader.expect("6 unread");
    reader.send("gc");
    reader.expect_rank(1, 2);
    reader.send("j");
    reader.expect_rank(2, 2);
    reader.send("k");
    reader.expect_rank(1, 2);
    // Archived-only deliveries are not in All Unread. Observe each PTY
    // chunk rather than coalescing consecutive updates: a speculative
    // decrement followed immediately by a repair is still a visible bug.
    let start = Instant::now();
    loop {
        if let Ok(bytes) = reader.frames.recv_timeout(POLL) {
            reader.parser.process(&bytes);
        }
        let screen = reader.parser.screen();
        let rows: Vec<_> = screen.rows(0, COLS).collect();
        let badge = screen
            .rows(0, COLS / 5)
            .find(|line| line.contains("All Unread"))
            .unwrap_or_default();
        let total = badge.split_whitespace().last();
        assert!(
            total != Some("5") && !rows.iter().any(|row| row.contains("5 unread")),
            "Archived-only mark changed global unread:\n{}",
            screen.contents()
        );
        if rows[0].contains("1/2")
            && rows[1].contains("> ")
            && rows[1].contains("Rust と日本語")
            && rows[2].contains("●★")
            && rows[2].contains("Safer updates with SQLite")
            && total == Some("6")
            && rows.iter().any(|row| row.contains("6 unread"))
        {
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "{}", screen.contents());
    }
    assert!(article(&profile, &profile.older)["read_at"].is_string());
    assert_eq!(profile.json(&["unread"])["unread"], 6);
    reader.quit();
}

fn release_binary() -> PathBuf {
    let path = PathBuf::from(std::env::var_os("PERCH_TUI_RELEASE").unwrap());
    assert!(path.is_absolute() && path.is_file(), "{path:?}");
    path
}

#[test]
#[ignore = "run against a verified extracted distribution via PERCH_TUI_RELEASE"]
fn release_dwell_contract() {
    let binary = release_binary();
    default_case(&binary);
    settings_case(&binary);
    reload_case(&binary);
    read_only_case(&binary);
    archived_case(&binary);
}

const RACE_DELAY: Duration = Duration::from_secs(3);

fn arm_second(reader: &mut Reader, count: usize) -> Instant {
    let start = Instant::now();
    reader.send("j");
    reader.expect_rank(2, count);
    start
}

fn assert_pre_deadline(start: Instant, event: &str) {
    assert!(
        start.elapsed() < RACE_DELAY,
        "{event} completed after the test deadline: {:?}",
        start.elapsed()
    );
}

fn observe_after_old_deadline(reader: &mut Reader, start: Instant) {
    let end = start + RACE_DELAY + Duration::from_millis(300);
    passive(reader, end.saturating_duration_since(Instant::now()));
}

#[test]
fn external_read_unread_aba_and_repeated_unread_retire_old_timers() {
    external_read_case(Path::new(BIN));
}

fn external_read_case(binary: &Path) {
    let profile = fixture(binary, Some("[general]\noffline=true\nremember_ui=false\n"));
    let mut reader = Reader::start(&profile, &[]);
    reader.expect_rank(1, 8);

    // Both commands are separate processes using the real profile owner's IPC.
    // A final unread boolean alone cannot distinguish this ABA from no change.
    let started = arm_second(&mut reader, 8);
    assert_eq!(
        profile.json(&["article", "read", &profile.older])["changed"],
        1
    );
    assert_eq!(
        profile.json(&["article", "unread", &profile.older])["changed"],
        1
    );
    assert_pre_deadline(started, "IPC read/unread pair");
    observe_after_old_deadline(&mut reader, started);
    assert_second(&mut reader, &profile, false);

    reader.send("k");
    reader.expect_rank(1, 8);
    let started = arm_second(&mut reader, 8);
    // This row is already explicitly pinned unread. There is no visible flag
    // change, yet the explicit command must supersede the selection's epoch.
    assert_eq!(
        profile.json(&["article", "unread", &profile.older])["changed"],
        0
    );
    assert_pre_deadline(started, "IPC same-state unread");
    observe_after_old_deadline(&mut reader, started);
    assert_second(&mut reader, &profile, false);

    // A genuinely new selection can still mark the article (the manual
    // unread veto belongs to the superseded selection, not the whole app).
    reader.send("k");
    reader.expect_rank(1, 8);
    let restarted = arm_second(&mut reader, 8);
    reader.expect("7 unread");
    assert!(restarted.elapsed() >= RACE_DELAY);
    assert_second(&mut reader, &profile, true);
    reader.quit();
}

#[test]
fn exit_while_last_row_is_armed_and_explicit_click_on_a_sole_entry() {
    edges_case(Path::new(BIN));
}

fn edges_case(binary: &Path) {
    let profile = fixture(
        binary,
        Some(
            "[general]\noffline=true\nremember_ui=false\n[ui.articles]\nauto_mark_read_delay='800ms'\n",
        ),
    );
    let db = Store::open(profile.data().join("perch.db")).unwrap();
    let article_ids = db
        .list(&perch_storage::SearchOptions::default())
        .unwrap()
        .into_iter()
        .map(|row| (row.entry.title, row.id))
        .collect::<std::collections::HashMap<_, _>>();
    let first = article_ids["海辺の図書館"];
    let last = article_ids["Writing an Atom feed"];
    let other: Vec<_> = article_ids
        .into_values()
        .filter(|id| ![first, last].contains(id))
        .collect();
    assert_eq!(db.change(&other, &Change::Read(true), 1).unwrap(), 6);
    let (first, last) = (first.to_string(), last.to_string());
    drop(db);

    let mut reader = Reader::start(&profile, &[]);
    reader.expect_rank(1, 2);
    reader.send("G");
    reader.expect_rank(2, 2);
    reader.expect("Writing an Atom feed");
    reader.quit();
    profile.wait_available();
    assert_eq!(profile.json(&["unread"])["unread"], 2);
    assert!(article(&profile, &last)["read_at"].is_null());

    // Selecting the last row explicitly is eligible, but the frozen list's
    // membership, rank and preceding unread entry cannot move on commit.
    let mut reader = Reader::start(&profile, &[]);
    reader.expect_rank(1, 2);
    reader.send("G");
    reader.expect_rank(2, 2);
    reader.expect("1 unread");
    reader.expect_rank(2, 2);
    assert!(article(&profile, &last)["read_at"].is_string());
    assert!(article(&profile, &first)["read_at"].is_null());
    reader.send("R");
    reader.expect_rank(1, 1);
    passive(&mut reader, Duration::from_millis(1050));
    assert!(article(&profile, &first)["read_at"].is_null());
    // A real click on the lone (already displayed) row is intentional.
    reader.send("\x1b[<0;41;2M\x1b[<0;41;2m");
    reader.expect("0 unread");
    reader.expect_rank(1, 1);
    assert!(article(&profile, &first)["read_at"].is_string());
    reader.send("R");
    reader.expect("No unread articles");
    reader.quit();
    assert_eq!(profile.json(&["unread"])["unread"], 0);
}

fn held_refresh(
    profile: &Profile,
    socket: &TcpListener,
    feed: &str,
) -> (std::net::TcpStream, String) {
    let job = profile.json(&["update", "--background", "--force", "--feed", feed]);
    let id = job["job_id"]
        .as_u64()
        .expect("queued IPC refresh")
        .to_string();
    let stream = accept_complete_loopback_request(socket, "/dwell-test-feed");
    assert_eq!(profile.json(&["job", "status", &id])["state"], "running");
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    (stream, id)
}

fn complete_refresh(
    profile: &Profile,
    reader: &mut Reader,
    mut stream: std::net::TcpStream,
    job: &str,
    item: &str,
) {
    let xml = format!(
        "<rss version=\"2.0\"><channel><title>Dwell feed</title>\
         <link>https://example.invalid/dwell</link><description>Isolated test</description>\
         {item}</channel></rss>"
    );
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}", xml.len()).unwrap();
    drop(stream);
    let start = Instant::now();
    loop {
        let result = profile.json(&["job", "status", job]);
        if result["state"] == "succeeded" {
            return;
        }
        assert_eq!(result["state"], "running", "{result}");
        assert!(start.elapsed() < TIMEOUT, "{result}");
        reader.process();
    }
}

fn wait_selected_fixture_row(reader: &mut Reader, title: &str, read: bool) {
    let start = Instant::now();
    loop {
        reader.process();
        let screen = reader.parser.screen();
        let row = screen.rows(COLS / 5 + 1, 61).nth(2).unwrap();
        if row.contains(title) && row.starts_with(if read { "> " } else { ">●" }) {
            return;
        }
        assert!(
            start.elapsed() < TIMEOUT,
            "expected selected fixture row {title:?} (read={read}):\n{}",
            screen.contents()
        );
    }
}

#[test]
fn real_refresh_preserves_unrelated_dwell_but_cancels_on_selected_revision() {
    refresh_case(Path::new(BIN));
}

fn refresh_case(binary: &Path) {
    let profile = fixture(
        binary,
        Some(
            "[general]\nremember_ui=false\n[refresh]\nstartup=false\ninterval='manual'\n[network.proxy]\nmode='off'\n[notifications]\nenabled=false\n",
        ),
    );
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let db = Store::open(profile.data().join("perch.db")).unwrap();
    let feed = db
        .add_feed(&Feed {
            title: "Dwell feed".into(),
            url: format!("http://{}/dwell-test-feed", socket.local_addr().unwrap()),
            paused: true,
            ..Feed::default()
        })
        .unwrap();
    let first = db
        .ingest(
            feed,
            &[Entry {
                external_id: Some("stable-first".into()),
                url: "https://example.invalid/dwell/first".into(),
                title: "Dwell first edition".into(),
                ..Entry::default()
            }],
            1_790_000_001_000,
        )
        .unwrap()
        .new[0]
        .to_string();
    let second = db
        .ingest(
            feed,
            &[Entry {
                external_id: Some("selected-story".into()),
                url: "https://example.invalid/dwell/selected".into(),
                title: "Dwell initial edition".into(),
                body: "The original selected article.".into(),
                ..Entry::default()
            }],
            1_790_000_000_000,
        )
        .unwrap()
        .new[0]
        .to_string();
    drop(db);
    let feed = feed.to_string();
    let mut reader = Reader::start(&profile, &[]);
    let waiting = Instant::now();
    while !reader
        .parser
        .screen()
        .rows(0, COLS / 5)
        .any(|row| row.contains("Dwell feed"))
    {
        reader.process();
        assert!(
            waiting.elapsed() < TIMEOUT,
            "loopback subscription did not enter the sidebar:\n{}",
            reader.parser.screen().contents()
        );
    }
    click_sidebar(&mut reader, "Dwell feed");
    reader.expect_rank(1, 2);
    reader.send("\t");

    let (stream, job) = held_refresh(&profile, &socket, &feed);
    let started = arm_second(&mut reader, 2);
    complete_refresh(
        &profile,
        &mut reader,
        stream,
        &job,
        r#"<item><title>Dwell unrelated arrival</title><guid isPermaLink="false">late-arrival</guid><link>https://example.invalid/dwell/late</link></item>"#,
    );
    assert_pre_deadline(started, "unrelated refresh");
    wait_selected_fixture_row(&mut reader, "Dwell initial edition", true);
    reader.expect_rank(2, 2);
    assert!(article(&profile, &second)["read_at"].is_string());
    assert!(article(&profile, &first)["read_at"].is_null());
    assert_eq!(profile.json(&["unread"])["unread"], 10);

    assert_eq!(profile.json(&["article", "unread", &second])["changed"], 1);
    wait_selected_fixture_row(&mut reader, "Dwell initial edition", false);
    let before = article(&profile, &second)["revision"].as_i64().unwrap();
    let (stream, job) = held_refresh(&profile, &socket, &feed);
    reader.send("k");
    reader.expect_rank(1, 2);
    let started = arm_second(&mut reader, 2);
    complete_refresh(
        &profile,
        &mut reader,
        stream,
        &job,
        r#"<item><title>Dwell revised edition</title><guid isPermaLink="false">selected-story</guid><link>https://example.invalid/dwell/selected</link><description>A meaningful change to the selected article.</description></item>"#,
    );
    assert_pre_deadline(started, "selected revision refresh");
    wait_selected_fixture_row(&mut reader, "Dwell revised edition", false);
    observe_after_old_deadline(&mut reader, started);
    let revised = article(&profile, &second);
    assert_eq!(revised["entry"]["title"], "Dwell revised edition");
    assert!(revised["revision"].as_i64().unwrap() > before);
    assert!(revised["read_at"].is_null(), "{revised}");
    assert!(article(&profile, &first)["read_at"].is_null());
    assert_eq!(profile.json(&["unread"])["unread"], 11);
    reader.expect_rank(2, 2);

    reader.send("k");
    reader.expect_rank(1, 2);
    arm_second(&mut reader, 2);
    wait_selected_fixture_row(&mut reader, "Dwell revised edition", true);
    assert!(article(&profile, &second)["read_at"].is_string());
    reader.quit();
}

#[test]
#[ignore = "run additional real-terminal races against the exact extracted distribution"]
fn release_dwell_boundaries() {
    let binary = release_binary();
    external_read_case(&binary);
    edges_case(&binary);
    refresh_case(&binary);
}

fn sample(reader: &Reader, label: &str) -> process_resources::ResourceSample {
    let s = resources(reader.child.process_id().unwrap());
    println!(
        "{label}: rss={}B peak={}B threads={} handles/fds={} cpu={:.4}s",
        s.rss_bytes, s.peak_bytes, s.threads, s.handles, s.cpu_seconds
    );
    s
}

fn report_times(label: &str, times: &mut [Duration]) {
    times.sort_unstable();
    let n = times.len();
    println!(
        "{label}: n={n} p50={:.3}ms p95={:.3}ms max={:.3}ms",
        times[(n - 1) / 2].as_secs_f64() * 1000.0,
        times[(n * 95).div_ceil(100) - 1].as_secs_f64() * 1000.0,
        times[n - 1].as_secs_f64() * 1000.0
    );
}

#[test]
#[ignore = "use scripts/dwell_probe.py with a marked virtual corpus; writes only to the clone"]
fn release_dwell_large() {
    let data = PathBuf::from(std::env::var_os("PERCH_DWELL_DATA").unwrap())
        .canonicalize()
        .unwrap();
    assert!(
        data.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("phase6-dwell-")
    );
    assert!(data.join("PERCH-DWELL-CLONE").is_file());
    assert!(!data.join("PERCH-SYNTHETIC").exists());
    let binary = release_binary();
    let db = Store::reader(data.join("perch.db")).unwrap();
    let stats = db.stats().unwrap();
    assert!(matches!(stats.articles, 300_000 | 1_000_000));
    assert_eq!(stats.unread * 10, stats.articles);
    drop(db);
    let unread = stats.unread as usize;
    let mut profile = fixture(
        &binary,
        Some(
            "[general]\noffline=true\nremember_ui=false\n[storage]\nretention='unlimited'\n[ui.articles]\nauto_mark_read_delay='350ms'\n",
        ),
    );
    profile.benchmark_data = Some(data);
    let mut reader = Reader::start(&profile, &[]);
    reader.expect_rank(1, unread);
    // Let the initial asynchronous whole-tree count settle before measuring
    // single-row decrements. The synthetic fixture contains real subscriptions.
    passive(&mut reader, Duration::from_secs(2));
    let delay = Duration::from_millis(350);
    let mut state = Vec::new();
    let mut status = Vec::new();
    let mut cursor = Vec::new();
    let mut scroll = Vec::new();
    let mut realign = Vec::new();
    // All comparisons use the external PTY/ConPTY observer: key delivery is
    // included, i.e. conservative latency bounds, not internal handler timings.
    let apply = |reader: &mut Reader, rank: usize| {
        let start = Instant::now();
        reader.send("j");
        reader.expect_rank(rank, unread);
        let row = |r: &Reader| r.parser.screen().rows(33, 61).nth(rank).unwrap();
        // The rank header and selected row may cross PTY read boundaries.
        while !row(reader).starts_with(">●") {
            reader.process();
            assert!(
                start.elapsed() < TIMEOUT,
                "unread rank {rank}: {}",
                reader.parser.screen().contents()
            );
        }
        let visible = start.elapsed();
        while !row(reader).starts_with("> ") {
            reader.process();
            assert!(
                start.elapsed() < TIMEOUT,
                "rank {rank}: {}",
                reader.parser.screen().contents()
            );
        }
        let changed = start.elapsed();
        assert!(changed >= delay, "early read {changed:?}");
        // Status and row can arrive in the same read. Do not add a whole
        // polling interval to the latency when the status is already visible.
        let count = format!("{} unread", unread + 1 - rank);
        if !reader.parser.screen().contents().contains(&count) {
            reader.expect(&count);
        }
        let counted = start.elapsed();
        assert!(
            reader
                .parser
                .screen()
                .rows(0, COLS)
                .next()
                .unwrap()
                .contains(&format!("{rank}/{unread}"))
        );
        (visible, changed - delay, counted - delay)
    };
    apply(&mut reader, 2);
    assert_eq!(profile.json(&["unread"])["unread"], unread - 1);
    let before = sample(&reader, "after warm-up");
    // Repeatedly arm for the next unread item and return to the already-read
    // selection, requiring a physical frame for every transition.
    for _ in 0..100 {
        for (key, rank) in [("j", 3), ("k", 2)] {
            let start = Instant::now();
            reader.send(key);
            reader.expect_rank(rank, unread);
            cursor.push(start.elapsed());
        }
    }
    for _ in 0..20 {
        let start = Instant::now();
        reader.send("\x1b[6~");
        reader.wait_screen("PageDown rank", |s| {
            s.split(|c: char| !(c.is_ascii_digit() || c == '/'))
                .any(|word| {
                    word.strip_suffix(&format!("/{unread}"))
                        .and_then(|n| n.parse::<usize>().ok())
                        .is_some_and(|n| (3..150).contains(&n))
                })
        });
        scroll.push(start.elapsed());
        reader.send("gg");
        reader.expect_rank(1, unread);
        reader.send("j");
        reader.expect_rank(2, unread);
    }
    passive(&mut reader, delay + Duration::from_millis(100));
    assert_eq!(profile.json(&["unread"])["unread"], unread - 1);
    sample(&reader, "after rapid cancellation");
    for rank in 3..=22 {
        let (move_time, row, count) = apply(&mut reader, rank);
        realign.push(move_time);
        state.push(row);
        status.push(count);
        assert_eq!(profile.json(&["unread"])["unread"], unread + 1 - rank);
    }
    passive(&mut reader, delay + Duration::from_millis(100));
    let after = sample(&reader, "after 21 committed reads");
    assert!(after.handles <= before.handles + 24);
    assert!(after.threads <= before.threads + 2);
    assert!(after.rss_bytes <= before.rss_bytes + 128 * 1024 * 1024);
    report_times("rapid cursor", &mut cursor);
    report_times("PageDown", &mut scroll);
    report_times("cursor before dwell", &mut realign);
    report_times("key to confirmed row minus 350ms", &mut state);
    report_times("key to global count minus 350ms", &mut status);
    let exit = Instant::now();
    reader.quit();
    println!(
        "quit and terminal restoration: {:.3}ms",
        exit.elapsed().as_secs_f64() * 1000.0
    );
    profile.wait_available();
    assert_eq!(profile.json(&["unread"])["unread"], unread - 21);
}
