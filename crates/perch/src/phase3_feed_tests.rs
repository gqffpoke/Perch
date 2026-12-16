use super::*;
use std::time::Duration;

fn profile(global: bool, interval: &str) -> (tempfile::TempDir, Paths, Engine) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::resolve(&config::Options {
        config_dir: Some(temp.path().join("config")),
        data_dir: Some(temp.path().join("data")),
        ..Default::default()
    })
    .unwrap();
    fs::create_dir_all(&paths.config).unwrap();
    write_config(&paths, global, interval);
    let engine = Engine::new(paths.clone(), false).unwrap();
    engine.ensure_database().unwrap();
    (temp, paths, engine)
}

fn write_config(paths: &Paths, global: bool, interval: &str) {
    fs::write(paths.config.join("config.toml"),format!(
        "[storage]\nunread_on_update = {global}\n[refresh]\ninterval = {interval:?}\n[network.proxy]\nmode = \"off\"\n"
    )).unwrap();
}

fn reload(engine: &Engine) {
    let start = Instant::now();
    while !engine.poll_config().unwrap() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(125));
    }
}

fn new_feed(engine: &Engine, settings: Value) -> Feed {
    engine
        .write(|db| {
            let id = db.add_feed(&Feed {
                url: "https://fixture.invalid/rss".into(),
                settings,
                ..Feed::default()
            })?;
            Ok(db.feed(id)?)
        })
        .unwrap()
}

fn item(n: u32, version: u32) -> fetch::Entry {
    fetch::Entry {
        title: format!("Synthetic story {n}"),
        body: format!("Substantive content version {version}"),
        external_id: Some(format!("fixture-{n}")),
        url: Some(format!("https://fixture.invalid/story/{n}")),
        ..Default::default()
    }
}

fn response(entries: Vec<fetch::Entry>) -> fetch::Fetch {
    fetch::Fetch {
        status: 200,
        feed: Some(fetch::Feed {
            title: "Synthetic feed".into(),
            entries,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn edit(engine: &Engine, id: i64, changes: &[&str]) {
    let output = engine
        .execute(
            Command::Feed(FeedCmd::Edit {
                id,
                url: None,
                title: None,
                folder: None,
                pinned: None,
                auth: None,
                settings: changes.iter().map(|s| s.to_string()).collect(),
            }),
            Format::Json,
            true,
            false,
        )
        .unwrap();
    assert_eq!(output.code, 0, "{}", output.stderr);
}

#[test]
fn inherited_update_policy_reloads_and_survives_restart_preserving_ack_semantics() {
    let (_temp, paths, engine) = profile(true, "15m");
    let at = now();
    let mut feed = new_feed(&engine, json!({}));
    // Exercise the subscription persistence path to detect historical sticky inheritance.
    engine.persistable_feed(&mut feed);
    engine.write(|db| Ok(db.save_feed(&feed)?)).unwrap();
    assert!(feed.settings.get("mark_unread_on_update").is_none());
    engine
        .accept(&mut feed, response(vec![item(1, 1)]), at, false)
        .unwrap();
    let article = engine.read(|db| Ok(db.article_ids()?[0])).unwrap();
    let check = |engine: &Engine, want_unread: bool| {
        let row = engine.read(|db| Ok(db.article(article)?)).unwrap();
        assert_eq!(row.read_at.is_none(), want_unread);
        assert!(row.unconfirmed);
    };

    engine
        .write(|db| Ok(db.change(&[article], &Change::Read(true), at + 1)?))
        .unwrap();
    write_config(&paths, false, "15m");
    reload(&engine);
    engine
        .accept(&mut feed, response(vec![item(1, 2)]), at + 2, false)
        .unwrap();
    check(&engine, false);
    assert!(feed.settings.get("mark_unread_on_update").is_none());

    drop(engine);
    let engine = Engine::new(paths.clone(), false).unwrap();
    engine.ensure_database().unwrap();
    engine
        .accept(&mut feed, response(vec![item(1, 3)]), at + 3, false)
        .unwrap();
    check(&engine, false);
    edit(&engine, feed.id, &["mark_unread_on_update=true"]);
    engine
        .accept(&mut feed, response(vec![item(1, 4)]), at + 4, false)
        .unwrap();
    check(&engine, true);
    engine
        .write(|db| Ok(db.change(&[article], &Change::Read(true), at + 5)?))
        .unwrap();
    edit(&engine, feed.id, &["mark_unread_on_update=inherit"]);
    engine
        .accept(&mut feed, response(vec![item(1, 6)]), at + 6, false)
        .unwrap();
    check(&engine, false);

    write_config(&paths, true, "15m");
    reload(&engine);
    engine
        .accept(&mut feed, response(vec![item(1, 7)]), at + 7, false)
        .unwrap();
    check(&engine, true);
    engine
        .write(|db| Ok(db.change(&[article], &Change::Read(true), at + 8)?))
        .unwrap();
    edit(&engine, feed.id, &["mark_unread_on_update=false"]);
    engine
        .accept(&mut feed, response(vec![item(1, 9)]), at + 9, false)
        .unwrap();
    check(&engine, false);
    edit(&engine, feed.id, &["mark_unread_on_update=inherit"]);
    engine
        .accept(&mut feed, response(vec![item(1, 10)]), at + 10, false)
        .unwrap();
    check(&engine, true);
}

#[test]
fn in_flight_edits_and_offline_restart_keep_server_deadlines() {
    let (_temp, paths, engine) = profile(false, "15m");
    let at = 1_799_000_000_000;
    let mut feed = new_feed(&engine, json!({"interval":"manual"}));
    let interval_edit = feed.clone();
    let mut first = response(vec![item(1, 1)]);
    first.cache_fresh_for = Some(7_200);
    first.fresh_for = Some(7_200);
    engine.accept(&mut feed, first, at, false).unwrap();
    assert_eq!(feed.next_fetch, refresh::NEVER);
    edit(&engine, feed.id, &["interval=\"15m\""]);
    let live = engine.read(|db| Ok(db.feed(feed.id)?)).unwrap();
    assert_eq!(live.next_fetch, at + 7_200_000);

    let mut held = live.clone();
    edit(&engine, feed.id, &["interval=\"manual\""]);
    engine
        .accept(
            &mut held,
            fetch::Fetch {
                status: 304,
                ..Default::default()
            },
            at + 30_000,
            false,
        )
        .unwrap();
    assert_eq!(held.next_fetch, refresh::NEVER);
    assert_eq!(held.settings["interval"], "manual");

    edit(&engine, feed.id, &["interval=inherit"]);
    write_config(&paths, false, "5m");
    reload(&engine);
    assert_eq!(
        engine.read(|db| Ok(db.feed(feed.id)?.next_fetch)).unwrap(),
        at + 7_200_000
    );
    drop(engine);
    write_config(&paths, false, "60m");
    let restarted = Engine::new(paths, false).unwrap();
    restarted.ensure_database().unwrap();
    assert_eq!(
        restarted
            .read(|db| Ok(db.feed(feed.id)?.next_fetch))
            .unwrap(),
        at + 7_200_000
    );
    assert!(engine_accepts_stale_transport(&restarted, interval_edit, at).is_err());
}

fn engine_accepts_stale_transport(
    engine: &Engine,
    mut previous: Feed,
    at: i64,
) -> Result<RefreshReport> {
    edit(engine, previous.id, &["encoding=\"ISO-2022-JP\""]);
    engine.accept(
        &mut previous,
        response(vec![item(4, 1)]),
        at + 40_000,
        false,
    )
}

#[test]
fn surge_staleness_and_permanent_move_are_public_and_verified() {
    let (_temp, _paths, engine) = profile(false, "15m");
    let at = now() - 120_000;
    let mut feed = new_feed(&engine, json!({"surge_threshold":1,"stale_after":"1m"}));
    let redirect = |status, url: &str, sensitive| fetch::Redirect {
        status,
        url: url.into(),
        sensitive,
    };
    let mut first = response(vec![item(1, 1), item(2, 1)]);
    first.redirects = vec![redirect(301, "https://fixture.invalid/new", false)];
    let report = engine.accept(&mut feed, first, at, false).unwrap();
    assert!(report.notice.contains("unusually many new articles"));
    assert!(report.notice.contains("permanent URL change proposed"));
    assert!(feed_validation::stale(
        &feed,
        &engine.settings(),
        at + 90_000
    ));
    assert_eq!(feed.settings["pending_move"], "https://fixture.invalid/new");
    let out = engine
        .execute(
            Command::Feed(FeedCmd::ApplyMove { id: feed.id }),
            Format::Json,
            true,
            false,
        )
        .unwrap();
    assert_eq!(out.code, 0);
    feed = engine.read(|db| Ok(db.feed(feed.id)?)).unwrap();
    assert_eq!(feed.url, "https://fixture.invalid/new");
    assert!(feed.settings.get("pending_move").is_none());

    edit(
        &engine,
        feed.id,
        &["auto_move=true", "surge_threshold=0", "stale_after=\"off\""],
    );
    feed = engine.read(|db| Ok(db.feed(feed.id)?)).unwrap();
    let mut next = response(vec![item(1, 1), item(2, 1), item(3, 1)]);
    next.redirects = vec![redirect(308, "https://fixture.invalid/final", false)];
    let report = engine.accept(&mut feed, next, at + 1_000, false).unwrap();
    assert!(report.notice.contains("moved permanently"));
    assert!(!report.notice.contains("unusually"));
    assert_eq!(feed.url, "https://fixture.invalid/final");
    assert!(!feed_validation::stale(
        &feed,
        &engine.settings(),
        at + 90_000
    ));

    let mut private = response(vec![item(1, 1)]);
    private.redirects = vec![redirect(301, "https://fixture.invalid/", true)];
    engine
        .accept(&mut feed, private, at + 2_000, false)
        .unwrap();
    assert!(feed.settings.get("pending_move").is_none());
    assert_eq!(feed.url, "https://fixture.invalid/final");
    let mut other = response(vec![item(1, 1)]);
    other.redirects = vec![redirect(308, "https://moved.fixture.invalid/reader", false)];
    engine.accept(&mut feed, other, at + 3_000, false).unwrap();
    assert_eq!(
        feed.url, "https://fixture.invalid/final",
        "auto_move must never change origin"
    );
    assert_eq!(
        feed.settings["pending_move"],
        "https://moved.fixture.invalid/reader"
    );
}

#[test]
fn credential_profile_reload_drops_old_response_and_disables_private_validators() {
    let (_temp, paths, engine) = profile(false, "15m");
    let profile = |reference: &str, store: bool| {
        format!(
            "[auth.provider]\nkind=\"bearer\"\norigins=[\"https://fixture.invalid\"]\nsecret=\"env:PERCH_TEST_NOT_A_SECRET\"\nurl_ref={reference:?}\nstore_content={store}\n"
        )
    };
    fs::write(
        paths.config.join("config.toml"),
        profile("env:PERCH_TEST_PRIVATE_A", false),
    )
    .unwrap();
    reload(&engine);
    let mut feed = engine
        .write(|db| {
            let mut new = Feed {
                auth: Some("provider".into()),
                url: "https://fixture.invalid/feed".into(),
                ..Default::default()
            };
            engine.persistable_feed(&mut new);
            let id = db.add_feed(&new)?;
            Ok(db.feed(id)?)
        })
        .unwrap();
    let original = feed_schedule::transport_policy(&engine.settings(), &feed);
    fs::write(
        paths.config.join("config.toml"),
        profile("env:PERCH_TEST_PRIVATE_B", true),
    )
    .unwrap();
    reload(&engine);
    let at = now();
    let mut old = response(vec![item(1, 1)]);
    old.etag = Some("old-address-validator".into());
    let error = engine
        .accept_timed(&mut feed, old, at, 0, false, original)
        .unwrap_err();
    assert_eq!(error_code(&error), 7);
    assert!(engine.read(|db| Ok(db.article_ids()?.is_empty())).unwrap());
    feed = engine.read(|db| Ok(db.feed(feed.id)?)).unwrap();
    let mut new = response(vec![item(2, 1)]);
    new.etag = Some("current-address-validator".into());
    engine.accept(&mut feed, new, at, false).unwrap();
    assert!(
        engine
            .read(|db| Ok(db.feed(feed.id)?.etag.is_none()))
            .unwrap()
    );
    assert_eq!(engine.read(|db| Ok(db.article_ids()?.len())).unwrap(), 1);
}
