use perch_storage::{Entry, Error, Feed, Result, SearchOptions, Store};
use rusqlite::{Connection, OpenFlags};

#[test]
fn archived_preference_cannot_hide_a_story_with_a_live_delivery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("perch.db");
    let db = Store::open(&path)?;
    let a = db.add_feed(&Feed {
        url: "https://a.invalid/feed".into(),
        ..Feed::default()
    })?;
    let b = db.add_feed(&Feed {
        url: "https://b.invalid/feed".into(),
        ..Feed::default()
    })?;
    let story = |title: &str| Entry {
        url: "https://story.invalid/1".into(),
        title: title.into(),
        ..Default::default()
    };
    let id = db.ingest(a, &[story("Archived")], 1)?.new[0];
    assert_eq!(db.ingest(b, &[story("Live")], 2)?.new_sources, [id]);
    let archived_entry = db
        .entries(id)?
        .into_iter()
        .find(|e| e.feed_id == a)
        .unwrap()
        .id;
    db.remove_feed(a, false)?;
    assert!(matches!(
        db.choose_source(archived_entry),
        Err(Error::Invalid(_))
    ));
    assert_eq!(db.list(&SearchOptions::default())?[0].entry.feed_id, b);
    assert_eq!(db.unread()?, 1);
    db.check()?;
    let checked = dir.path().join("checked-backup.db");
    db.backup(&checked)?;
    // Simulate data produced by the old unguarded selection, with internally
    // consistent sort keys, to exercise the invariant check for backup/restore.
    let tamper = |path: &std::path::Path| -> Result<()> {
        Connection::open(path)?.execute(
            "UPDATE articles SET representative=?1,chosen=1,title_key='archived',feed_key='https://a.invalid/feed' WHERE id=?2",
            [archived_entry, id],
        )?;
        Ok(())
    };
    tamper(&path)?;
    tamper(&checked)?;
    let destination = Store::open(dir.path().join("restore-target.db"))?;
    let retained = destination.add_feed(&Feed {
        url: "https://preserve.invalid/rss".into(),
        ..Default::default()
    })?;
    assert!(destination.restore(&checked).is_err());
    assert_eq!(
        destination.feed(retained)?.url,
        "https://preserve.invalid/rss"
    );
    assert_eq!(destination.stats()?.articles, 0);
    assert!(matches!(
        db.check(),
        Err(Error::Invalid(
            "An archived representative shadows a live delivery"
        ))
    ));
    let backup = dir.path().join("invalid-selection.db");
    assert!(db.backup(&backup).is_err());
    assert!(!backup.exists());

    // An explicit manual preference still works when all deliveries are archived.
    db.remove_feed(b, false)?;
    db.choose_source(archived_entry)?;
    assert_eq!(db.article(id)?.entry.feed_id, a);
    assert_eq!(db.unread()?, 0);
    db.check()
}

#[test]
fn migrate_and_restore_legacy_archived_choices_using_a_live_source() -> Result<()> {
    let d = tempfile::tempdir()?;
    let old = d.path().join("legacy.db");
    let raw = Connection::open(&old)?;
    for file in [
        include_str!("../migrations/001.sql"),
        include_str!("../migrations/002.sql"),
        include_str!("../migrations/003.sql"),
    ] {
        raw.execute_batch(file)?;
    }
    raw.execute_batch(
        r#"PRAGMA application_id=0x50455243; PRAGMA user_version=3; PRAGMA foreign_keys=ON;
        BEGIN;
        INSERT INTO feeds(url,title,paused,archived,pinned,next_fetch,failures,settings,tags)
          VALUES ('https://archive.invalid/feed','Archive',0,1,0,0,0,'{}','[]'),
                 ('https://low.invalid/feed','Live low',0,0,0,0,0,'{}','[]'),
                 ('https://high.invalid/feed','Live high',0,0,0,0,0,'{"priority":9}','[]');
        INSERT INTO articles(id,representative,chosen,fetched,updated) VALUES (1,1,1,100,100);
        INSERT INTO article_states(article_id) VALUES (1);
        INSERT INTO feed_entries(id,article_id,feed_id,identity,title,url,author,content_hash,quality)
          VALUES (1,1,1,X'01','Archived','https://story.invalid/1','',X'00',0),
                 (2,1,2,X'01','Live low','https://story.invalid/1','',X'00',100),
                 (3,1,3,X'01','Live high','https://story.invalid/1','',X'00',0);
        INSERT INTO article_search(rowid,grams) VALUES (1,'archived'),(2,'live low'),(3,'live high');
        INSERT INTO short_search(rowid,grams) VALUES (1,'62'),(2,'6d'),(3,'6d');
        COMMIT;"#,
    )?;
    drop(raw);
    let db = Store::open(&old)?;
    assert_eq!(db.article(1)?.entry.title, "Live high");
    assert_eq!(db.list(&SearchOptions::default())?[0].id, 1);
    db.check()?;
    let before = std::fs::read_dir(d.path())?
        .flatten()
        .find(|f| f.file_name().to_string_lossy().contains("before-migration"))
        .unwrap()
        .path();
    let legacy = Connection::open_with_flags(&before, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    assert_eq!(
        legacy.query_row("SELECT representative FROM articles", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    let restore = Store::open(d.path().join("restore.db"))?;
    restore.restore(&before)?;
    assert_eq!(restore.article(1)?.entry.title, "Live high");
    assert_eq!(restore.unread()?, 1);
    restore.check()
}
