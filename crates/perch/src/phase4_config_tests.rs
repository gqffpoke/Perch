use super::*;
use std::time::Duration;

fn profile(config_text: &str) -> (tempfile::TempDir, Engine) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::resolve(&config::Options {
        config_dir: Some(temp.path().join("config")),
        data_dir: Some(temp.path().join("data")),
        ..Default::default()
    })
    .unwrap();
    fs::create_dir_all(&paths.config).unwrap();
    fs::write(paths.config.join("config.toml"), config_text).unwrap();
    let engine = Engine::new(paths, false).unwrap();
    engine.ensure_database().unwrap();
    (temp, engine)
}

fn poll_until(engine: &Engine, mut done: impl FnMut(std::result::Result<bool, String>) -> bool) {
    let limit = Instant::now() + Duration::from_secs(7);
    loop {
        if done(engine.poll_config()) {
            return;
        }
        assert!(
            Instant::now() < limit,
            "settings transition did not complete; {:?}",
            engine.config_error()
        );
        std::thread::sleep(Duration::from_millis(110));
    }
}

#[test]
fn valid_config_with_blocked_writer_stays_staged_and_retries_without_new_edit() {
    let (_temp, engine) = profile("[refresh]\ninterval='5m'\n");
    let file = engine.paths.config.join("config.toml");
    let marker = Store::restore_marker_path(&engine.paths.db);
    fs::write(&marker, "isolated failure fixture").unwrap();
    fs::write(file, "[refresh]\ninterval='60m'\n").unwrap();
    poll_until(&engine, |out| out.is_err());
    assert_eq!(
        engine.settings().config.refresh.interval,
        "5m",
        "the writer failed before the candidate could commit"
    );
    fs::remove_file(marker).unwrap();
    poll_until(&engine, |out| out == Ok(true));
    assert_eq!(engine.settings().config.refresh.interval, "60m");
}

#[test]
fn readonly_owner_does_not_publish_uncommitted_global_schedule_or_cosmetics() {
    let (_temp, writer) = profile("[refresh]\ninterval='5m'\n");
    let path = writer.paths.config.join("config.toml");
    let reader = Engine::new(writer.paths.clone(), true).unwrap();
    let version = reader.config_generation();

    fs::write(
        &path,
        "[refresh]\ninterval='60m'\n[logging]\nlevel='debug'\n",
    )
    .unwrap();
    poll_until(&reader, |out| out.is_err());
    assert_eq!(reader.config_generation(), version);
    assert_eq!(reader.settings().config.refresh.interval, "5m");
    assert_eq!(reader.settings().config.logging.level, "warn");

    fs::write(
        &path,
        "[refresh]\ninterval='5m'\n[logging]\nlevel='debug'\n",
    )
    .unwrap();
    poll_until(&reader, |out| out == Ok(true));
    assert_eq!(reader.config_generation(), version + 1);
    assert_eq!(reader.settings().config.logging.level, "debug");
}

const OLD: &str = "[refresh]\ninterval='manual'\n[auth.profile]\nkind='bearer'\nsecret='env:PERCH_FIXTURE_NOT_REAL'\norigins=['https://fixture.invalid']\nstore_content=true\n";
const RESTRICT: &str =
    "[general]\noffline=true\n[refresh]\ninterval='15m'\n[logging]\nlevel='debug'\njson=true\n";
const STORY_BODY: &str = "Distinct synthetic protected content for policy verification.";

fn saved_content(engine: &Engine) -> (i64, i64) {
    engine
        .write(|db| {
            let id = db.add_feed(&Feed {
                url: "https://fixture.invalid/feed".into(),
                auth: Some("profile".into()),
                settings: json!({"persist_content":true}),
                last_fetch: Some(now() - 100_000),
                next_fetch: refresh::NEVER,
                ..Feed::default()
            })?;
            let entry = Entry {
                url: "https://fixture.invalid/article".into(),
                title: "Private source fixture".into(),
                body: STORY_BODY.into(),
                external_id: Some("isolated-article".into()),
                ..Entry::default()
            };
            Ok((id, db.ingest(id, &[entry], now())?.new[0]))
        })
        .unwrap()
}

#[test]
fn restrictive_candidate_hides_content_until_both_durable_effects_commit() {
    for fault in [
        ConfigApplyFault::Capacity,
        ConfigApplyFault::Privacy,
        ConfigApplyFault::Schedule,
        ConfigApplyFault::Commit,
        ConfigApplyFault::Logging,
    ] {
        let (_temp, engine) = profile(OLD);
        let (feed, article) = saved_content(&engine);
        let generation = engine.config_generation();
        let admitted = engine.admission();
        *lock(&engine.reload_fault) = Some(fault);
        fs::write(engine.paths.config.join("config.toml"), RESTRICT).unwrap();

        poll_until(&engine, |out| out.is_err());
        assert_eq!(engine.config_generation(), generation);
        assert!(engine.config_pending() && engine.privacy_held());
        assert!(lock(&engine.live).network_held());
        assert!(engine.cancel_fetch.load(Ordering::Acquire));
        let active = engine.settings().config;
        assert_eq!(active.refresh.interval, "manual");
        assert_eq!(active.logging.level, "warn");
        assert!(active.auth["profile"].store_content);
        assert!(Arc::ptr_eq(&admitted, &engine.admission()));
        assert!(engine.read(|db| Ok(db.article(article)?)).is_err());
        assert!(
            engine.backup_list(Format::Json).is_ok(),
            "read-only administrative metadata is accessible"
        );
        assert!(engine.allow_work(Work::Fetch).is_err());
        // Direct storage reader (test only) verifies rollback, even if the
        // application currently blocks content. No forced data loss on error.
        let db = Store::reader(&engine.paths.db).unwrap();
        assert_eq!(db.article(article).unwrap().entry.body, STORY_BODY);
        assert_eq!(db.feed(feed).unwrap().next_fetch, refresh::NEVER);
        assert_eq!(db.feed(feed).unwrap().settings["persist_content"], true);
        drop(db);

        poll_until(&engine, |out| out == Ok(true));
        assert_eq!(engine.config_generation(), generation + 1);
        assert!(!engine.config_pending() && !engine.privacy_held());
        assert!(engine.settings().config.general.offline);
        assert_eq!(engine.settings().config.logging.level, "debug");
        assert!(!engine.settings().config.auth.contains_key("profile"));
        let db = Store::reader(&engine.paths.db).unwrap();
        assert!(db.article(article).unwrap().entry.body.is_empty());
        assert_ne!(db.feed(feed).unwrap().next_fetch, refresh::NEVER);
        assert_eq!(db.feed(feed).unwrap().settings["persist_content"], false);
        assert!(
            db.list(&SearchOptions {
                search: "Distinct".into(),
                ..Default::default()
            })
            .unwrap()
            .is_empty(),
            "obsolete search postings must be removed when privacy commits"
        );
    }
}

#[test]
fn competing_invalid_and_valid_bundles_do_not_publish_an_obsolete_candidate() {
    let (_temp, engine) = profile(OLD);
    let (_, article) = saved_content(&engine);
    let generation = engine.config_generation();
    let config = engine.paths.config.join("config.toml");
    let marker = Store::restore_marker_path(&engine.paths.db);
    fs::write(&marker, "isolated fixture").unwrap();
    fs::write(&config, RESTRICT).unwrap();
    poll_until(&engine, |out| out.is_err());
    fs::write(&config, "[invalid").unwrap();
    poll_until(&engine, |out| out.is_err() && !engine.config_pending());
    assert_eq!(engine.config_generation(), generation);
    assert!(engine.privacy_held() && engine.read(|db| Ok(db.article(article)?)).is_err());
    // A more recent valid bundle can supersede the pending candidate; the
    // restrictive latch remains until this newer application really commits.
    fs::write(&config, RESTRICT.replace("15m", "30m")).unwrap();
    fs::remove_file(marker).unwrap();
    poll_until(&engine, |out| out == Ok(true));
    assert_eq!(engine.settings().config.refresh.interval, "30m");
    assert_eq!(engine.config_generation(), generation + 1);
    assert!(
        engine
            .read(|db| Ok(db.article(article)?.entry.body.is_empty()))
            .unwrap()
    );
}

#[test]
fn restrictive_reload_failure_cancels_real_inflight_fetch_and_prevents_stale_reads() {
    use std::io::{Read, Write};
    let (_temp, engine) = profile(&format!("{OLD}\n[network.proxy]\nmode='off'\n"));
    let (_, article) = saved_content(&engine);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let feed = engine
        .write(|db| {
            Ok(db.add_feed(&Feed {
                url: format!("http://{}/read", listener.local_addr().unwrap()),
                ..Feed::default()
            })?)
        })
        .unwrap();
    let (read_private, private_ready) = std::sync::mpsc::channel();
    let (release_read, resume_read) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        let old_read = threads.spawn(|| {
            engine.read(move |db| {
                let body = db.article(article)?.entry.body;
                read_private.send(()).unwrap();
                resume_read.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(body)
            })
        });
        private_ready.recv_timeout(Duration::from_secs(3)).unwrap();
        let fetch = threads.spawn(|| engine.refresh(Scope::One(feed), true));
        let until = Instant::now() + Duration::from_secs(5);
        let mut connection = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < until, "real HTTP request never started");
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(error) => panic!("isolated listener: {error}"),
            }
        };
        // Winsock can inherit the listener's nonblocking mode on accept.
        // The fixture needs a bounded blocking read for the first HTTP byte.
        connection.set_nonblocking(false).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut first = [0];
        connection.read_exact(&mut first).unwrap();
        assert_eq!(first, *b"G");

        let file = engine.paths.config.join("config.toml");
        let marker = Store::restore_marker_path(&engine.paths.db);
        fs::write(&marker, "isolated blocked writer").unwrap();
        let restrictive = OLD.replace("store_content=true", "store_content=false");
        fs::write(
            file,
            format!("[general]\noffline=true\n{restrictive}\n[network.proxy]\nmode='off'\n"),
        )
        .unwrap();
        poll_until(&engine, |out| out.is_err());
        assert!(engine.settings().config.auth["profile"].store_content);
        assert!(!engine.settings().config.general.offline);
        assert!(engine.privacy_held());
        let body = "<rss version='2.0'><channel><title>Isolated test</title><item><title>Late obsolete response</title><guid>late</guid><description>Late story body</description></item></channel></rss>";
        // The request may already have closed when offline was staged.
        let _ = write!(
            connection,
            "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nETag: \"old\"\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        drop(connection);
        let err = fetch.join().unwrap().unwrap_err();
        assert_eq!(error_code(&err), 7);
        assert!(
            Store::reader(&engine.paths.db)
                .unwrap()
                .feed(feed)
                .unwrap()
                .etag
                .is_none()
        );

        fs::remove_file(marker).unwrap();
        poll_until(&engine, |out| out == Ok(true));
        assert!(!engine.privacy_held());
        assert!(engine.settings().config.general.offline);
        assert!(!engine.settings().config.auth["profile"].store_content);
        release_read.send(()).unwrap();
        assert_eq!(error_code(&old_read.join().unwrap().unwrap_err()), 3);
        engine
            .read(|db| {
                assert_eq!(
                    db.article_ids()?,
                    vec![article],
                    "late result was not committed"
                );
                assert!(db.article(article)?.entry.body.is_empty());
                Ok(())
            })
            .unwrap();
    });
}

#[test]
fn prepared_backup_is_destroyed_during_privacy_hold_and_after_new_generation() {
    for publish_while_held in [true, false] {
        let (temp, engine) = profile(OLD);
        let (_, article) = saved_content(&engine);
        let output_dir = temp.path().join("isolated-archives");
        fs::create_dir(&output_dir).unwrap();
        let output = output_dir.join("snapshot.db");
        let marker = Store::restore_marker_path(&engine.paths.db);
        let work = crate::jobs::Progress::default();
        let (prepared, boundary) = std::sync::mpsc::channel();
        let (resume, release) = std::sync::mpsc::channel();
        std::thread::scope(|threads| {
            let archive = threads.spawn(|| {
                engine.backup_snapshot_before_publication(
                    &output,
                    storage::ProfileBackupOptions::default(),
                    (!publish_while_held).then_some(&work),
                    move || {
                        prepared.send(()).unwrap();
                        release.recv_timeout(Duration::from_secs(10)).unwrap();
                    },
                )
            });
            boundary.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(!output.exists(), "staging is not the final archive");
            assert!(fs::read_dir(&output_dir).unwrap().next().is_some());

            fs::write(&marker, "isolated blocked writer").unwrap();
            fs::write(engine.paths.config.join("config.toml"), RESTRICT).unwrap();
            poll_until(&engine, |out| out.is_err());
            assert!(engine.privacy_held());
            if !publish_while_held {
                fs::remove_file(&marker).unwrap();
                poll_until(&engine, |out| out == Ok(true));
                assert!(
                    !engine.privacy_held(),
                    "only the stale epoch now blocks the rename"
                );
            }
            resume.send(()).unwrap();
            let error = archive.join().unwrap().unwrap_err();
            assert!(matches!(
                error.downcast_ref(),
                Some(storage::Error::Cancelled)
            ));
        });
        assert!(!output.exists());
        assert!(
            fs::read_dir(&output_dir).unwrap().next().is_none(),
            "unpublished temporary archive removed"
        );
        if publish_while_held {
            fs::remove_file(marker).unwrap();
            poll_until(&engine, |out| out == Ok(true));
        }
        engine
            .backup_snapshot(&output, storage::ProfileBackupOptions::default(), None)
            .unwrap();
        let clean = Store::reader(&output).unwrap();
        clean.check().unwrap();
        assert!(clean.article(article).unwrap().entry.body.is_empty());
    }
}

#[test]
fn cancellation_and_no_clobber_at_exact_backup_publication_boundary() {
    let (temp, engine) = profile(OLD);
    saved_content(&engine);
    let work = crate::jobs::Progress::default();
    let output = temp.path().join("late-cancel").join("snapshot.db");
    let result = engine.backup_snapshot_before_publication(
        &output,
        storage::ProfileBackupOptions::default(),
        Some(&work),
        || work.request_cancel(),
    );
    assert!(matches!(
        result.unwrap_err().downcast_ref(),
        Some(storage::Error::Cancelled)
    ));
    assert!(!output.exists());
    assert!(
        fs::read_dir(output.parent().unwrap())
            .unwrap()
            .next()
            .is_none()
    );

    let output = temp
        .path()
        .join("contended-destination")
        .join("snapshot.db");
    let winner = b"existing archive must remain untouched";
    let result = engine.backup_snapshot_before_publication(
        &output,
        storage::ProfileBackupOptions::default(),
        None,
        || {
            assert!(!output.exists());
            fs::write(&output, winner).unwrap();
        },
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&output).unwrap(), winner);
    assert_eq!(fs::read_dir(output.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn contention_keeps_the_active_generation_and_requires_no_second_file_edit() {
    let (_temp, engine) = profile("[refresh]\ninterval='5m'\n");
    let path = engine.paths.db.clone();
    let (ready, started) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        let locker = threads.spawn(move || {
            Store::open(path)
                .unwrap()
                .atomic::<_, storage::Error>(|_| {
                    ready.send(()).unwrap();
                    let _ = resume.recv_timeout(Duration::from_secs(12));
                    Ok(())
                })
                .unwrap();
        });
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        let config = engine.paths.config.join("config.toml");
        fs::write(config, "[refresh]\ninterval='20m'\n").unwrap();
        poll_until(&engine, |out| out.is_err());
        assert_eq!(engine.settings().config.refresh.interval, "5m");
        release.send(()).unwrap();
        locker.join().unwrap();
        poll_until(&engine, |out| out == Ok(true));
        assert_eq!(engine.settings().config.refresh.interval, "20m");
    });
}
