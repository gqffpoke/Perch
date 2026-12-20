use perch_storage::{Change, Entry, Feed, Result, SearchOptions, Store};
use std::sync::{Arc, atomic::AtomicBool};
use tempfile::tempdir;

fn options(sort: &str) -> SearchOptions {
    SearchOptions {
        sort: sort.into(),
        limit: Some(2),
        ..Default::default()
    }
}
fn ids(store: &Store, sort: &str, ascending: bool) -> Result<Vec<i64>> {
    let mut result = vec![];
    let mut q = options(sort);
    q.ascending = ascending;
    for _ in 0..8 {
        let page = store.list(&q)?;
        let Some(last) = page.last() else {
            break;
        };
        q.before = Some((last.fetched, last.id));
        result.extend(page.iter().map(|a| a.id));
    }
    Ok(result)
}

fn feed(db: &Store, name: &str, url: &str, folder: &str) -> Result<i64> {
    db.add_feed(&Feed {
        title: name.into(),
        url: url.into(),
        folder: folder.into(),
        ..Default::default()
    })
}

fn incoming(
    db: &Store,
    feed: i64,
    ext: &str,
    url: &str,
    title: &str,
    now: i64,
) -> Result<perch_storage::IngestReport> {
    db.ingest(
        feed,
        &[Entry {
            external_id: Some(ext.into()),
            url: url.into(),
            title: title.into(),
            ..Default::default()
        }],
        now,
    )
}

#[test]
fn indexed_order_tracks_mutations_without_changing_frozen_ordinals() -> Result<()> {
    let dir = tempdir()?;
    let store = Store::open(dir.path().join("perch.db"))?;
    let a = feed(
        &store,
        "Ｔ ｅ ｃ ｈ",
        "https://one.invalid/rss",
        "Parent/One",
    )?;
    let b = feed(&store, "T e c h", "https://two.invalid/rss", "Parent/Two")?;
    let c = feed(&store, "alpha", "https://three.invalid/rss", "")?;
    let id = incoming(&store, a, "one", "https://shared.invalid/1", "Ａ", 1)?.new[0];
    let very = incoming(&store, b, "two", "https://shared.invalid/2", "a", 2)?.new[0];
    let last = incoming(&store, c, "three", "https://shared.invalid/3", "Z", 3)?.new[0];
    assert_eq!(
        incoming(&store, b, "one-copy", "https://shared.invalid/1", "f", 4)?.new_sources,
        [id]
    );
    assert_eq!(ids(&store, "title", true)?, [id, very, last]);
    assert_eq!(ids(&store, "feed", true)?, [last, id, very]);
    let mut snapshot_options = options("title");
    snapshot_options.ascending = true;
    snapshot_options.limit = None;
    let frozen = store.snapshot(&snapshot_options, Arc::new(AtomicBool::new(false)))?;
    incoming(&store, a, "one", "https://shared.invalid/1", "全", 5)?;
    assert_eq!(store.article(id)?.entry.feed_id, a);
    assert_eq!(ids(&store, "title", false)?, [id, last, very]);
    let mut changed = store.feed(b)?;
    changed.title = "000".into();
    store.save_feed(&changed)?;
    assert_eq!(ids(&store, "feed", true)?, [very, last, id]);
    let copy = store
        .entries(id)?
        .into_iter()
        .find(|p| p.feed_id == b)
        .unwrap()
        .id;
    let mut preferred = store.feed(b)?;
    preferred.settings = serde_json::json!({"priority":1});
    store.save_feed(&preferred)?;
    assert_eq!(store.article(id)?.entry.feed_id, b);
    preferred.settings = serde_json::json!({});
    store.save_feed(&preferred)?;
    assert_eq!(store.article(id)?.entry.feed_id, a);
    store.choose_source(copy)?;
    let mut original = store.feed(a)?;
    original.settings = serde_json::json!({"priority":9});
    store.save_feed(&original)?;
    assert_eq!(store.article(id)?.entry.feed_id, b);
    assert_eq!(ids(&store, "title", true)?, [very, id, last]);
    assert_eq!(ids(&store, "feed", false)?, [last, very, id]);
    assert_eq!(frozen.ids(0..3, &AtomicBool::new(false))?, [id, very, last]);
    let split = store.separate(copy)?;
    assert_eq!(ids(&store, "title", false)?, [id, last, split, very]);
    store.remove_feed(b, false)?;
    assert_eq!(ids(&store, "title", true)?, [last, id]);
    store.check()?;
    Ok(())
}

#[test]
fn unread_counts_deduplicate_nested_and_archived_deliveries() -> Result<()> {
    let dir = tempdir()?;
    let db = Store::open(dir.path().join("perch.db"))?;
    let a = feed(&db, "a", "https://a.invalid/rss", "Root/Nested")?;
    let b = feed(&db, "b", "https://b.invalid/rss", "Root")?;
    let c = feed(&db, "c", "https://c.invalid/rss", "Root/Nested")?;
    let d = feed(&db, "d", "https://d.invalid/rss", "")?;
    let one = incoming(&db, a, "x", "https://shared.invalid/1", "shared", 1)?.new[0];
    for f in [b, c] {
        assert_eq!(
            incoming(&db, f, "x", "https://shared.invalid/1", "shared", 2)?.new_sources,
            [one]
        );
    }
    let two = incoming(&db, c, "y", "https://shared.invalid/2", "archived only", 3)?.new[0];
    let three = incoming(&db, d, "z", "https://shared.invalid/3", "unfiled", 4)?.new[0];
    db.change(&[one, three], &Change::Star(true), 5)?;
    db.change(&[two], &Change::Later(true), 5)?;
    db.change(&[three], &Change::Hide(true), 5)?;
    db.remove_feed(c, false)?;
    let result = db.unread_counts()?;
    assert_eq!(
        (
            result.total,
            result.starred,
            result.read_later,
            result.hidden,
            result.archived
        ),
        (1, 1, 1, 1, 2)
    );
    assert_eq!((result.feeds[&a], result.feeds[&b]), (1, 1));
    assert_eq!(
        (result.folders["Root"], result.folders["Root/Nested"]),
        (1, 1)
    );
    assert!(!result.feeds.contains_key(&c));
    assert!(!result.folders.contains_key(""));
    db.rename_folder("Root", "Moved")?;
    db.change(&[one], &Change::Read(true), 6)?;
    let result = db.unread_counts()?;
    assert_eq!((result.total, result.archived, result.hidden), (0, 1, 1));
    let sidebar = db.sidebar_counts(Arc::default())?;
    assert_eq!((sidebar.total, sidebar.visible), (0, 1));
    assert_eq!(sidebar.visible_folders["Moved"], 1);
    assert_eq!(sidebar.visible_feeds[&b], 1);
    assert!(!sidebar.visible_feeds.contains_key(&c));
    assert!(!sidebar.visible_feeds.contains_key(&d));
    db.change(&[one], &Change::Read(false), 7)?;
    assert_eq!(db.unread_counts()?.folders["Moved"], 1);
    let cancelled = Arc::new(AtomicBool::new(true));
    assert!(matches!(
        db.unread_counts_with_cancel(cancelled.clone()),
        Err(perch_storage::Error::Cancelled)
    ));
    assert!(matches!(
        db.query_count_with_cancel(&SearchOptions::default(), cancelled),
        Err(perch_storage::Error::Cancelled)
    ));
    assert_eq!(db.unread_counts()?.total, 1);
    Ok(())
}

#[test]
fn migrate_legacy_representatives_and_restore_verified_keys() -> Result<()> {
    let dir = tempdir()?;
    let old = dir.path().join("v3.db");
    let raw = rusqlite::Connection::open(&old)?;
    for sql in [
        include_str!("../migrations/001.sql"),
        include_str!("../migrations/002.sql"),
        include_str!("../migrations/003.sql"),
    ] {
        raw.execute_batch(sql)?;
    }
    raw.execute_batch(
        "PRAGMA application_id=0x50455243; PRAGMA user_version=3; PRAGMA foreign_keys=ON;
        BEGIN; INSERT INTO feeds(url,title,paused,archived,pinned,next_fetch,failures,settings,tags)
               VALUES('https://v3.invalid/rss','Ｑ',0,0,0,0,0,'{}','[]');
        INSERT INTO articles(fetched,updated,representative) VALUES(1,1,1);
        INSERT INTO article_states(article_id) VALUES(1);
        INSERT INTO feed_entries(article_id,feed_id,identity,title,url,author,content_hash,quality)
            VALUES(1,1,X'01','Ａ','https://v3.invalid/1','',X'00',0);
        INSERT INTO article_search(rowid,grams) VALUES(1,'a');
        INSERT INTO short_search(rowid,grams) VALUES(1,'62');
        COMMIT;",
    )?;
    drop(raw);
    let db = Store::open(&old)?;
    assert_eq!(db.stats()?.version, 5);
    db.check()?;
    let before = std::fs::read_dir(dir.path())?
        .flatten()
        .find(|f| f.file_name().to_string_lossy().contains("before-migration"))
        .expect("safety copy")
        .path();
    let safety =
        rusqlite::Connection::open_with_flags(&before, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    assert_eq!(
        safety.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        3
    );
    let recovered = Store::open(dir.path().join("recovered.db"))?;
    let listing = || {
        std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|f| f.file_name().to_string_lossy().into_owned())
            .filter(|f| f.starts_with('.') || f.contains("before-migration"))
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before_restore = listing();
    recovered.restore(&before)?;
    assert_eq!(
        listing(),
        before_restore,
        "no staging artifacts in the live data directory"
    );
    assert_eq!(recovered.article(1)?.entry.title, "Ａ");
    recovered.check()?;
    let raw = rusqlite::Connection::open(&old)?;
    raw.execute("UPDATE articles SET title_key='stale' WHERE id=1", [])?;
    assert!(db.check().is_err());
    let broken = dir.path().join("broken.db");
    assert!(db.backup(&broken).is_err());
    assert!(!broken.exists());
    db.rebuild_search()?;
    db.check()
}

#[test]
fn record_fetch_can_title_default_subscription_without_stale_key() -> Result<()> {
    let d = tempdir()?;
    let db = Store::open(d.path().join("perch.db"))?;
    let f = db.add_feed(&Feed {
        url: "https://v4.invalid/untitled".into(),
        ..Default::default()
    })?;
    let other = feed(&db, "b", "https://v4.invalid/titled", "")?;
    let one = incoming(&db, f, "one", "https://v4.invalid/1", "First", 1)?.new[0];
    let two = incoming(&db, other, "two", "https://v4.invalid/2", "Second", 2)?.new[0];
    assert_eq!(ids(&db, "feed", true)?, [two, one]);
    let mut fetched = db.feed(f)?;
    fetched.title = "Ａ".into();
    db.record_fetch(&fetched, &perch_storage::FetchRecord::default())?;
    assert_eq!(ids(&db, "feed", true)?, [one, two]);
    db.check()
}
