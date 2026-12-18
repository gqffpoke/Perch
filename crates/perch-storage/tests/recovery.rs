use perch_storage::{Change, Entry, Feed, Result, SearchOptions, Store};
use rusqlite::{Connection, params};
use std::{fs, process::Command};
use tempfile::tempdir;

fn setup(s: &Store) -> Result<(i64, i64)> {
    let f = s.add_feed(&Feed {
        url: "https://a.example/rss".into(),
        ..Default::default()
    })?;
    let id = s
        .ingest(
            f,
            &[Entry {
                url: "https://a.example/article".into(),
                title: "多言語 feed".into(),
                body: "testable content".into(),
                ..Default::default()
            }],
            100,
        )?
        .new[0];
    Ok((f, id))
}

#[test]
fn schema_guard_migration_and_foreign_keys() -> Result<()> {
    let tmp = tempdir()?;
    let file = tmp.path().join("v1.db");
    {
        let db = Connection::open(&file)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA application_id=0x50455243; PRAGMA user_version=1;",
        )?;
        db.execute_batch(include_str!("../migrations/001.sql"))?;
        assert!(
            db.execute(
                "INSERT INTO folders(parent_id,name,norm) VALUES(99,'m','m')",
                []
            )
            .is_err()
        );
        db.execute_batch("INSERT INTO folders(name,norm) VALUES('x','x');")?;
        assert!(
            db.execute("INSERT INTO folders(name,norm) VALUES('X','x')", [])
                .is_err()
        );
        assert!(
            db.execute(
                "INSERT INTO folders(name,norm,sort_order) VALUES('y','y','not an integer')",
                []
            )
            .is_err()
        );
        db.execute_batch("BEGIN;
            INSERT INTO feeds(url,title,paused,archived,pinned,next_fetch,failures,settings,tags) VALUES('https://old.example/','old',0,0,0,0,0,'{}','[]');
            INSERT INTO articles(fetched,updated,representative) VALUES(1,1,1);
            INSERT INTO article_states(article_id) VALUES(1);
            INSERT INTO feed_entries(article_id,feed_id,identity,title,url,author,content_hash,quality) VALUES(1,1,X'01','東京 検索','https://old.example/article','',X'CA',0);
            COMMIT;")?;
    }
    assert!(Store::reader(&file).is_err());
    let store = Store::open(&file)?;
    assert!(
        fs::read_dir(tmp.path())?
            .flatten()
            .any(|f| f.file_name().to_string_lossy().contains("before-migration"))
    );
    assert_eq!(
        store
            .list(&SearchOptions {
                search: "検索".into(),
                ..Default::default()
            })?
            .len(),
        1
    );
    store.check()?;
    let foreign = tmp.path().join("other.db");
    let db = Connection::open(&foreign)?;
    db.execute_batch("CREATE TABLE unrelated(id TEXT);")?;
    assert!(Store::open(&foreign).is_err());
    db.execute_batch("PRAGMA user_version=2147483647;")?;
    assert!(Store::open(&foreign).is_err());
    Ok(())
}

#[test]
fn crash_mid_write_and_restart() -> Result<()> {
    // Drop deliberately does not run in the child. No external profile is used.
    const CHILD: &str = "PERCH_TEST_UNCOMMITTED_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let path = std::env::current_dir()?.join("crash.db");
        if !path.is_file()
            || !path
                .parent()
                .is_some_and(|dir| dir.join("disposable.fixture").is_file())
        {
            return Err(perch_storage::Error::Invalid("No isolated crash fixture"));
        }
        let s = Store::open(&path)?;
        s.atomic(|db| -> Result<()> {
            db.change(&[1], &Change::Read(true), 123)?;
            let mut feed = db.feed(1)?;
            feed.folder = "not committed".into();
            db.save_feed(&feed)?;
            std::process::exit(37);
        })?;
        unreachable!();
    }
    let tmp = tempdir()?;
    fs::write(tmp.path().join("disposable.fixture"), b"")?;
    let path = tmp.path().join("crash.db");
    let (f, id) = setup(&Store::open(&path)?)?;
    let status = Command::new(std::env::current_exe()?)
        .current_dir(tmp.path())
        .arg("--exact")
        .arg("crash_mid_write_and_restart")
        .env(CHILD, "1")
        .status()?;
    assert_eq!(status.code(), Some(37));
    let restored = Store::open(path)?;
    assert_eq!(restored.feed(f)?.id, f);
    assert_eq!(restored.article(id)?.read_at, None);
    assert_eq!(restored.undo()?, 0);
    assert!(restored.folders()?.is_empty());
    restored.check()
}

#[test]
fn secret_free_profile_backup_and_tampered_restore() -> Result<()> {
    let tmp = tempdir()?;
    let p = tmp.path().join("source.db");
    let s = Store::open(&p)?;
    let (_, id) = setup(&s)?;
    s.change(&[id], &Change::Later(true), 11)?;
    let config = tmp.path().join("settings");
    fs::create_dir_all(config.join("themes"))?;
    fs::write(
        config.join("config.toml"),
        "[auth.site]\nsecret = 'env:PERCH_FAKE'\n# PRIVATE-COMMENT\n",
    )?;
    fs::write(config.join("themes/dark.toml"), "name = 'dark'\n")?;
    fs::write(
        config.join("private.toml"),
        "secret = 'PRIVATE-UNRELATED'\n",
    )?;
    let backup = tmp.path().join("verified.db");
    s.backup_profile(&backup, &config)?;
    assert!(s.backup_profile(&backup, &config).is_err());
    assert!(!String::from_utf8_lossy(&fs::read(&backup)?).contains("PRIVATE-"));
    fs::write(
        config.join("config.toml"),
        "[auth.site]\nsecret = 'PRIVATE-DUMMY'\n",
    )?;
    let blocked = tmp.path().join("never.db");
    assert!(s.backup_profile(&blocked, &config).is_err());
    assert!(!blocked.exists());
    let out = tmp.path().join("other-settings");
    fs::create_dir_all(&out)?;
    fs::write(out.join("config.toml"), "version = 0\n")?;
    fs::write(out.join("unrelated.toml"), "user = 1\n")?;
    let restored = Store::open(tmp.path().join("recovered.db"))?;
    restored.restore_profile(&backup, &out)?;
    assert_eq!(restored.article(id)?, s.article(id)?);
    assert!(fs::read_to_string(out.join("config.toml"))?.contains("env:PERCH_FAKE"));
    assert!(out.join("themes/dark.toml").is_file());
    assert!(out.join("unrelated.toml").is_file());
    let malicious = Connection::open(&backup)?;
    malicious.execute(
        "INSERT INTO profile_files VALUES(?,?)",
        params!["themes/../../escape.toml", "version=1"],
    )?;
    assert!(restored.restore_profile(&backup, &out).is_err());
    assert!(!tmp.path().join("escape.toml").exists());
    assert_eq!(restored.article(id)?, s.article(id)?);
    malicious.execute("CREATE TABLE unexpected(x TEXT)", [])?;
    assert!(restored.restore(&backup).is_err());
    restored.check()
}

#[test]
fn restricted_sources_do_not_pollute_public_content_or_indices() -> Result<()> {
    let tmp = tempdir()?;
    let s = Store::open(tmp.path().join("secure.db"))?;
    let (_, id) = setup(&s)?;
    let f = s.add_feed(&Feed {
        url: "https://private.example/".into(),
        auth: Some("account".into()),
        ..Default::default()
    })?;
    let protected = Entry {
        url: "https://a.example/article".into(),
        external_id: Some("PRIVATE-IDENTITY".into()),
        title: "ok".into(),
        summary: "PRIVATE-TRAILER".into(),
        body: "PRIVATE-CONTENT".into(),
        attachments: vec![perch_storage::Attachment {
            url: "https://private.example/restricted?sig=PRIVATE-KEY".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    s.ingest(f, &[protected], 3)?;
    assert_eq!(s.entries(id)?.len(), 2);
    assert_eq!(s.article(id)?.entry.body, "testable content");
    assert!(
        s.list(&SearchOptions {
            search: "private".into(),
            ..Default::default()
        })?
        .is_empty()
    );
    assert!(
        s.add_feed(&Feed {
            url: "https://a.example/rss?access_token=PRIVATE-TOKEN".into(),
            ..Default::default()
        })
        .is_err()
    );
    let destination = tmp.path().join("secure-backup.db");
    s.backup(&destination)?;
    assert!(!String::from_utf8_lossy(&fs::read(destination)?).contains("PRIVATE-"));
    Ok(())
}

#[test]
fn revoked_content_and_signed_attachment_urls_are_not_searchable() -> Result<()> {
    let d = tempdir()?;
    let db = Store::open(d.path().join("app.db"))?;
    let f = db.add_feed(&Feed {
        url: "https://feed.test/rss".into(),
        ..Default::default()
    })?;
    let e=Entry{url:"https://article.test/".into(),title:"A publication".into(),
        body:r#"<a href="https://files.test/x?x=0&amp;access_token=FAKESECRET">public label</a> novelbody"#.into(),
        summary:"https://files.test/signed?sessionid=FAKESECRET".into(),
        ..Default::default()};
    let id = db.ingest(f, &[e], 10)?.new[0];
    assert!(
        db.list(&SearchOptions {
            search: "fakesecret".into(),
            ..Default::default()
        })?
        .is_empty()
    );
    assert!(db.article(id)?.entry.body.contains("public label"));
    let mut feed = db.feed(f)?;
    feed.settings = serde_json::json!({"persist_content":false});
    db.save_feed(&feed)?;
    assert!(db.article(id)?.entry.body.is_empty());
    assert!(
        db.list(&SearchOptions {
            search: "novelbody".into(),
            ..Default::default()
        })?
        .is_empty()
    );
    let snapshot = d.path().join("result.db");
    db.backup(&snapshot)?;
    let raw = fs::read(&snapshot)?;
    let text = String::from_utf8_lossy(&raw);
    assert!(!text.contains("FAKESECRET"));
    assert!(!text.contains("novelbody"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn backup_does_not_follow_configuration_links() -> Result<()> {
    let tmp = tempdir()?;
    let db = Store::open(tmp.path().join("perch.db"))?;
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&cfg)?;
    fs::write(tmp.path().join("outside.toml"), "outside = true\n")?;
    std::os::unix::fs::symlink(tmp.path().join("outside.toml"), cfg.join("config.toml"))?;
    assert!(db.backup_profile(tmp.path().join("bad.db"), &cfg).is_err());
    assert!(!tmp.path().join("bad.db").exists());
    Ok(())
}

#[test]
fn failed_profile_validation_leaves_database_and_configuration_unchanged() -> Result<()> {
    let tmp = tempdir()?;
    let src = Store::open(tmp.path().join("source.db"))?;
    setup(&src)?;
    let backup = tmp.path().join("before.db");
    let cfg = tmp.path().join("settings");
    fs::create_dir(&cfg)?;
    fs::write(cfg.join("config.toml"), "unknown_setting = 0\n")?;
    src.backup_profile(&backup, &cfg)?;
    let target = Store::open(tmp.path().join("out.db"))?;
    fs::write(cfg.join("config.toml"), "known_setting = 1\n")?;
    let result = target.restore_profile_checked(backup, &cfg, |stage| {
        assert_ne!(stage, cfg);
        assert!(fs::read_to_string(stage.join("config.toml"))?.contains("unknown_setting"));
        Err(perch_storage::Error::Invalid("App rejected archive"))
    });
    assert!(result.is_err());
    assert_eq!(target.stats()?.articles, 0);
    assert_eq!(
        fs::read_to_string(cfg.join("config.toml"))?,
        "known_setting = 1\n"
    );
    Ok(())
}
