//! Delayed reads are conditional state transitions, not manual edits.
use perch_core::Effects;
use perch_storage::{Change, Entry, Error, Feed, Result, SearchOptions, Store, UnreadCounts};
use std::{cell::Cell, sync::atomic::AtomicBool};

fn feed(db: &Store, name: &str, folder: &str) -> Result<i64> {
    db.add_feed(&Feed {
        url: format!("https://{name}.invalid/rss"),
        title: name.into(),
        folder: folder.into(),
        ..Feed::default()
    })
}

fn story(id: &str, body: &str) -> Entry {
    Entry {
        external_id: Some(id.to_owned()),
        url: format!("https://example.invalid/{id}"),
        title: format!("Article {id}"),
        body: body.into(),
        ..Entry::default()
    }
}

#[test]
fn applies_once_keeps_revision_unconfirmed_and_preserves_manual_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("perch.db");
    let db = Store::open(&path)?;
    let f = feed(&db, "one", "news")?;
    let id = db.ingest(f, &[story("1", "before")], 1)?.new[0];
    db.ingest(f, &[story("1", "new content")], 2)?;
    let token = db.article(id)?.read_epoch;
    db.change(&[id], &Change::Later(true), 3)?;
    db.change(&[id], &Change::AddTag("keep".into()), 4)?;
    db.change(&[id], &Change::Star(true), 5)?;
    let before = db.article(id)?;
    assert_eq!(before.read_epoch, token, "no unrelated invalidation");
    assert!(before.unconfirmed);
    let impact = db.auto_mark_read(id, token, 10, || Some(()))?.unwrap();
    assert_eq!(
        (
            impact.total,
            impact.unconfirmed,
            impact.starred,
            impact.read_later
        ),
        (1, 1, 1, 1)
    );
    let read = db.article(id)?;
    assert_eq!(read.read_at, Some(10));
    assert!(read.read_epoch > token && read.starred && read.read_later && read.unconfirmed);
    assert_eq!(read.tags, before.tags);
    assert_eq!(read.revision, before.revision);
    assert_eq!(db.manual(id)?.read, None);
    assert!(serde_json::to_value(&read)?.get("read_epoch").is_none());
    assert_eq!(db.auto_mark_read(id, token, 11, || Some(()))?, None);
    assert_eq!(
        db.auto_mark_read(id, read.read_epoch, 12, || Some(()))?,
        None
    );
    assert_eq!(db.article(id)?, read, "read_at and epoch never extend");
    assert_eq!(db.undo()?, 1, "only the manual star was recorded");
    assert!(!db.article(id)?.starred);
    assert_eq!(db.article(id)?.read_at, Some(10));
    assert_eq!(db.redo()?, 1);
    assert_eq!(db.article(id)?, read);
    assert_eq!(Store::reader(&path)?.article(id)?, read);
    assert_eq!(db.prune(100 * 86400000, Some(90), None)?, 0);
    db.change(&[id], &Change::Open, 15)?;
    assert_eq!(db.article(id)?.read_at, Some(10));
    assert!(!db.article(id)?.unconfirmed);
    db.check()
}

#[test]
fn explicit_unread_undo_redo_hide_and_rule_aba_reject_old_tokens() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("perch.db");
    let db = Store::open(&path)?;
    let other = Store::open(&path)?;
    let f = feed(&db, "one", "")?;
    let id = db.ingest(f, &[story("1", "before")], 1)?.new[0];
    let reject = |epoch| -> Result<()> {
        assert_eq!(db.auto_mark_read(id, epoch, 5, || Some(()))?, None);
        assert_eq!(db.article(id)?.read_at, None);
        Ok(())
    };
    let initial = db.article(id)?.read_epoch;
    other.change(&[id], &Change::Read(true), 2)?;
    other.undo()?;
    reject(initial)?;
    let token = db.article(id)?.read_epoch;
    other.redo()?;
    other.change(&[id], &Change::Read(false), 2)?;
    reject(token)?;
    let pinned = db.article(id)?.read_epoch;
    assert_eq!(
        other.plan_change(&[id], &Change::Read(false), 3)?.changed,
        0
    );
    assert_eq!(db.article(id)?.read_epoch, pinned, "preflight is read-only");
    assert_eq!(other.change(&[id], &Change::Read(false), 3)?, 0);
    reject(pinned)?;
    let next = db.article(id)?.read_epoch;
    other.change(&[id], &Change::Hide(true), 4)?;
    reject(db.article(id)?.read_epoch)?;
    other.change(&[id], &Change::Hide(false), 4)?;
    reject(next)?;
    other.change(&[id], &Change::Reset, 4)?;
    let rule_epoch = db.article(id)?.read_epoch;
    other.apply_effects(
        &[(
            id,
            Effects {
                read: true,
                ..Default::default()
            },
        )],
        4,
        false,
    )?;
    other.apply_effects(&[(id, Effects::default())], 4, false)?;
    reject(rule_epoch)?;
    // Leaving and deliberately reselecting uses the new epoch. No persistent
    // pin is created or taken away by dwelling, even after a manual unread.
    other.change(&[id], &Change::Read(false), 5)?;
    let current = db.article(id)?.read_epoch;
    assert!(db.auto_mark_read(id, current, 6, || Some(()))?.is_some());
    assert_eq!(db.manual(id)?.read, Some(false));
    assert!(matches!(other.undo(), Err(Error::Conflict)));
    assert_eq!(db.article(id)?.read_at, Some(6));
    other.apply_effects(
        &[(
            id,
            Effects {
                read: true,
                ..Default::default()
            },
        )],
        7,
        false,
    )?;
    assert_eq!(db.article(id)?.read_at, None);
    db.check()
}

#[test]
fn source_and_revision_guards_do_not_depend_on_wall_time_or_list_position() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path().join("perch.db"))?;
    let a = feed(&db, "a", "")?;
    let b = feed(&db, "b", "")?;
    let id = db.ingest(a, &[story("1", "first")], 1)?.new[0];
    let unread = SearchOptions {
        unread: true,
        ..Default::default()
    };
    let snapshot = db.snapshot(&unread, Default::default())?;
    let visible =
        || -> Result<_> { Ok(snapshot.page(&db, 0, 1, &AtomicBool::new(false))?.remove(0)) };
    let token = visible()?.article.read_epoch;
    db.ingest(a, &[story("2", "unrelated")], 1)?;
    db.ingest(a, &[story("1", " <b>first</b> ")], 1)?;
    assert_eq!(visible()?.article.read_epoch, token);
    db.ingest(a, &[story("1", "new")], 1)?;
    assert_eq!(db.auto_mark_read(id, token, 3, || Some(()))?, None);
    let revised = visible()?.article.read_epoch;
    assert_eq!(db.articles_by_id(&[id])?[0].read_epoch, revised);
    assert_eq!(
        db.list(&unread)?
            .iter()
            .find(|row| row.id == id)
            .unwrap()
            .read_epoch,
        revised
    );
    db.ingest(b, &[story("1", "long replacement content")], 1)?;
    let entries = db.entries(id)?;
    assert_eq!(entries[0].feed_id, b);
    db.choose_source(entries[1].id)?;
    assert_eq!(db.auto_mark_read(id, revised, 3, || Some(()))?, None);
    let joined = visible()?.article.read_epoch;
    let split = db.separate(entries[0].id)?;
    assert_eq!(db.auto_mark_read(id, joined, 3, || Some(()))?, None);
    let fresh = visible()?.article.read_epoch;
    assert!(db.auto_mark_read(id, fresh, 3, || Some(()))?.is_some());
    assert_eq!(visible()?.article.id, id);
    assert_eq!(visible()?.article.read_at, Some(3));
    assert!(!db.list(&unread)?.iter().any(|row| row.id == id));
    assert_eq!(db.article(split)?.read_at, None);
    db.ingest_with_update_policy(a, &[story("1", "again")], 4, true)?;
    assert_eq!(db.auto_mark_read(id, fresh, 5, || Some(()))?, None);
    assert_eq!(db.article(id)?.read_at, None);
    let before_delete = visible()?.article.read_epoch;
    db.delete(&[id], true)?;
    assert!(visible()?.removed);
    assert_eq!(db.auto_mark_read(id, before_delete, 6, || Some(()))?, None);
    db.check()
}

#[test]
fn sparse_counts_match_full_oracle_for_merged_live_and_archived_deliveries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path().join("perch.db"))?;
    let a = feed(&db, "a", "shared/a")?;
    let b = feed(&db, "b", "shared/b")?;
    let c = feed(&db, "c", "")?;
    let d = feed(&db, "d", "old")?;
    let id = db.ingest(a, &[story("1", "first")], 1)?.new[0];
    for source in [b, c, d] {
        assert_eq!(
            db.ingest(source, &[story("1", "body")], 1)?.new_sources,
            [id]
        );
    }
    let mut second = story("1", "duplicate delivery");
    second.external_id = Some("same-url".into());
    db.ingest(b, &[second], 2)?;
    db.ingest(a, &[story("1", "revised")], 3)?;
    db.change(&[id], &Change::Star(true), 4)?;
    db.change(&[id], &Change::Later(true), 4)?;
    db.remove_feed(d, false)?;
    let before = db.unread_counts()?;
    assert_eq!(
        (before.total, before.archived, before.unconfirmed),
        (1, 1, 1)
    );
    assert_eq!(before.feeds.len(), 3);
    assert_eq!(before.folders["shared"], 1);
    assert_eq!(before.folders[""], 1);
    assert_eq!(
        db.auto_mark_read(id, db.article(id)?.read_epoch, 5, || Some(()))?,
        Some(before)
    );
    assert_eq!(db.unread_counts()?, UnreadCounts::default());
    db.change(&[id], &Change::Read(false), 6)?;
    for source in [a, b, c] {
        db.remove_feed(source, false)?;
    }
    let archive = db.unread_counts()?;
    assert_eq!(
        (archive.total, archive.archived, archive.unconfirmed),
        (0, 1, 0)
    );
    assert_eq!(
        db.auto_mark_read(id, db.article(id)?.read_epoch, 7, || Some(()))?,
        Some(archive)
    );
    assert_eq!(db.unread_counts()?, UnreadCounts::default());
    db.check()
}

#[test]
fn cancellation_at_admission_and_commit_leave_epoch_row_and_redo_intact() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("perch.db");
    let db = Store::open(&path)?;
    let f = feed(&db, "fixture", "")?;
    let id = db.ingest(f, &[story("1", "body")], 1)?.new[0];
    db.change(&[id], &Change::Later(true), 1)?;
    db.undo()?;
    let original = db.article(id)?;
    assert_eq!(
        db.auto_mark_read(id, original.read_epoch, 2, || None::<()>)?,
        None
    );
    let first = Cell::new(true);
    assert_eq!(
        db.auto_mark_read(id, original.read_epoch, 2, || first
            .replace(false)
            .then_some(()))?,
        None
    );
    let reader = Store::reader(&path)?;
    assert_eq!(reader.article(id)?, original);
    assert!(
        reader
            .auto_mark_read(id, original.read_epoch, 2, || Some(()))
            .is_err()
    );
    assert!(
        db.auto_mark_read(id, original.read_epoch, 3, || Some(()))?
            .is_some()
    );
    assert_eq!(db.redo()?, 1);
    assert!(reader.article(id)?.read_later);
    assert_eq!(reader.article(id)?.read_at, Some(3));
    db.check()
}

#[test]
fn version_four_backup_is_untouched_and_restores_to_safe_epoch_zero() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("v4.db");
    let raw = rusqlite::Connection::open(&path)?;
    for sql in [
        include_str!("../migrations/001.sql"),
        include_str!("../migrations/002.sql"),
        include_str!("../migrations/003.sql"),
        include_str!("../migrations/004.sql"),
    ] {
        raw.execute_batch(sql)?;
    }
    raw.execute_batch(
        "PRAGMA application_id=0x50455243; PRAGMA user_version=4; PRAGMA foreign_keys=ON;
        BEGIN;
        INSERT INTO feeds(url,title,paused,archived,pinned,next_fetch,failures,settings,tags)
          VALUES('https://fixture.invalid/rss','News',0,0,0,0,0,'{}','[]');
        INSERT INTO articles(fetched,updated,representative,title_key,feed_key) VALUES(1,1,1,'story','news');
        INSERT INTO article_states(article_id,manual_read,starred) VALUES(1,0,1);
        INSERT INTO feed_entries(article_id,feed_id,identity,title,url,author,content_hash,quality)
          VALUES(1,1,X'01','Story','https://fixture.invalid/1','',X'00',0);
        INSERT INTO article_search(rowid,grams) VALUES(1,'story');
        INSERT INTO short_search(rowid,grams) VALUES(1,'74');
        COMMIT;"
    )?;
    drop(raw);
    assert!(Store::reader(&path).is_err());
    let db = Store::open(&path)?;
    assert_eq!(db.stats()?.version, 5);
    let backup = std::fs::read_dir(dir.path())?
        .flatten()
        .find(|file| {
            file.file_name()
                .to_string_lossy()
                .contains("before-migration")
        })
        .expect("migration safety copy")
        .path();
    let safety =
        rusqlite::Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    assert_eq!(
        safety.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
        4
    );
    assert!(
        safety
            .prepare("SELECT read_epoch FROM article_states")
            .is_err()
    );
    let restored = Store::open(dir.path().join("restore.db"))?;
    restored.restore(&backup)?;
    for store in [&db, &restored] {
        assert_eq!(store.article(1)?.read_epoch, 0);
        assert!(store.article(1)?.starred);
        assert_eq!(store.manual(1)?.read, Some(false));
        assert!(store.auto_mark_read(1, 0, 42, || Some(()))?.is_some());
        assert_eq!(store.article(1)?.read_at, Some(42));
        assert_ne!(store.article(1)?.read_epoch, 0);
        store.check()?;
    }
    Ok(())
}
