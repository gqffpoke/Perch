use perch_storage::{Change, Entry, Feed, Result, SearchOptions, Store};
use tempfile::tempdir;

fn feed(url: &str) -> Feed {
    Feed {
        url: url.to_string(),
        ..Default::default()
    }
}
fn article(id: &str, body: &str) -> Entry {
    Entry {
        external_id: Some(id.to_owned()),
        url: format!("https://example.org/{id}"),
        title: "📎Hello Ｃ＃".into(),
        body: body.to_owned(),
        ..Default::default()
    }
}
fn search(s: &Store, expr: &str) -> Result<Vec<i64>> {
    Ok(s.list(&SearchOptions {
        search: expr.into(),
        ..Default::default()
    })?
    .into_iter()
    .map(|a| a.id)
    .collect())
}

#[test]
fn durable_lifecycle() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("live.db");
    let s = Store::open(&db)?;
    let f = s.add_feed(&feed("https://example.org/feed"))?;
    let a = article("a", "The .NET 日本語 abcdefg");
    let id = s.ingest(f, &[a], 1)?.new[0];
    assert_eq!(s.unread()?, 1);
    for q in [
        "C#",
        ".NET",
        "日",
        "日本",
        "日本語",
        "title:C# body:日本",
        "body:bcde",
        "hello",
        "📎",
    ] {
        assert_eq!(search(&s, q)?, [id], "{q}");
    }
    s.change(&[id], &Change::Read(true), 2)?;
    assert_eq!(s.unread()?, 0);
    s.ingest(f, &[article("a", "<b>update</b>")], 3)?;
    assert!(s.article(id)?.unconfirmed);
    assert_eq!(s.undo()?, 1);
    assert_eq!(s.unread()?, 1);
    assert_eq!(s.article(id)?.entry.body, "<b>update</b>");
    assert_eq!(s.redo()?, 1);
    s.change(&[id], &Change::Open, 4)?;
    assert!(!s.article(id)?.unconfirmed);
    let reader = Store::reader(&db)?;
    assert!(reader.change(&[id], &Change::Read(false), 5).is_err());
    assert_eq!(s.article(id)?, reader.article(id)?);
    let path = dir.path().join("copy.db");
    s.backup(&path)?;
    let restored = Store::open(dir.path().join("restored.db"))?;
    restored.restore(&path)?;
    assert_eq!(s.article(id)?, restored.article(id)?);
    assert_eq!(s.delete(&[id], false)?, 1);
    assert!(s.ingest(f, &[article("a", "reissued")], 6)?.new.is_empty());
    s.check()?;
    Ok(())
}

#[test]
fn hierarchy_count_split_and_purge() -> Result<()> {
    let dir = tempdir()?;
    let s = Store::open(dir.path().join("perch.db"))?;
    let mut a = feed("https://one.example/feed");
    a.folder = "News/Europe".into();
    a.title = "alpha".into();
    let left = s.add_feed(&a)?;
    let mut b = feed("https://two.example/feed");
    b.folder = "Ｎｅｗｓ/Asia".into();
    b.title = "beta".into();
    let right = s.add_feed(&b)?;
    assert_eq!(s.feed(right)?.folder, "News/Asia");
    assert!(s.rename_folder("News", "News/Europe/News").is_err());
    s.rename_folder("News", "Saved")?;
    let mut one = article("shared", "alpha prose");
    one.url.push_str("?utm_source=one");
    let two = article("shared", "This is long beta prose.");
    let id = s.ingest(left, &[one], 1)?.new[0];
    assert_eq!(
        s.ingest(right, std::slice::from_ref(&two), 2)?.new_sources,
        [id]
    );
    assert!(search(&s, "feed:alpha body:beta")?.is_empty());
    assert_eq!(search(&s, "feed:beta body:beta")?, [id]);
    assert_eq!(s.article(id)?.entry.feed_id, right);
    let counts = s.unread_counts()?;
    assert_eq!(counts.folders["Saved"], 1);
    assert_eq!(counts.folders["Saved/Asia"], 1);
    assert_eq!(counts.total, 1);
    let sources = s.entries(id)?;
    s.choose_source(sources[1].id)?;
    assert_eq!(s.article(id)?.entry.feed_id, left);
    s.change(&[id], &Change::Star(true), 3)?;
    let split = s.separate(sources[0].id)?;
    assert!(s.article(split)?.starred);
    assert!(s.ingest(right, &[two], 5)?.new_sources.is_empty());
    assert_eq!(s.article_ids()?, [split, id]);
    s.remove_feed(right, false)?;
    assert_eq!(s.unread()?, 1);
    assert_eq!(
        s.list(&SearchOptions {
            starred: true,
            ..Default::default()
        })?
        .len(),
        2
    );
    s.remove_feed(right, true)?;
    assert!(s.article(split).is_err());
    s.remove_folder("Saved", false)?;
    assert_eq!(s.feed(left)?.folder, "Europe");
    s.check()
}

#[test]
fn history_is_atomic_across_failures_and_restarts() -> Result<()> {
    use perch_storage::Error;
    let dir = tempdir()?;
    let p = dir.path().join("perch.db");
    let s = Store::open(&p)?;
    let f = s.add_feed(&feed("https://example.org/rss"))?;
    let ids = s.ingest(f, &[article("a", "a"), article("b", "b")], 1)?.new;
    assert!(s.change(&[ids[0], 99], &Change::Read(true), 2).is_err());
    let abort: Result<()> = s.atomic(|db| {
        db.change(&ids, &Change::Read(true), 3)?;
        db.ingest(f, &[article("c", "not committed")], 3)?;
        Err(Error::Cancelled)
    });
    assert!(abort.is_err());
    assert_eq!(s.unread()?, 2);
    s.change(&ids, &Change::AddTag(" books ".into()), 3)?;
    s.change(&ids, &Change::Read(true), 4)?;
    s.change(&ids, &Change::Read(true), 5)?;
    assert_eq!(s.article(ids[0])?.read_at, Some(4));
    drop(s);
    let s = Store::open(&p)?;
    assert_eq!(s.undo()?, 2);
    assert_eq!(s.undo()?, 2);
    assert_eq!(s.article(ids[0])?.tags.len(), 0);
    assert_eq!(s.redo()?, 2);
    assert_eq!(s.redo()?, 2);
    assert_eq!(s.article(ids[1])?.tags, ["books"]);
    assert!(s.manual(ids[0])?.tags["books"]);
    let other = rusqlite::Connection::open(p)?;
    other.execute(
        "UPDATE article_states SET read_at=8 WHERE article_id=?",
        [ids[1]],
    )?;
    assert!(matches!(s.undo(), Err(Error::Conflict)));
    assert_eq!(s.article(ids[0])?.read_at, Some(4));
    assert_eq!(s.article(ids[1])?.read_at, Some(8));
    Ok(())
}

#[test]
fn retention_ignores_protected_states() -> Result<()> {
    let dir = tempdir()?;
    let s = Store::open(dir.path().join("test.db"))?;
    let f = s.add_feed(&feed("https://example.org/rss"))?;
    let batch: Vec<_> = (0..7).map(|i| article(&i.to_string(), "x")).collect();
    let ids = s.ingest(f, &batch, 1)?.new;
    s.change(&ids[1..], &Change::Read(true), 2)?;
    s.change(&[ids[0]], &Change::Hide(true), 3)?;
    s.change(&[ids[1]], &Change::Star(true), 3)?;
    s.change(&[ids[2]], &Change::Later(true), 3)?;
    s.change(&[ids[3]], &Change::AddTag("keep".into()), 3)?;
    s.ingest(f, &[article("4", "different")], 4)?;
    assert_eq!(s.prune(100 * 86400000, Some(90), None)?, 2);
    assert_eq!(s.article_ids()?.len(), 5);
    assert!(s.ingest(f, &batch[5..], 100 * 86400000 + 1)?.new.is_empty());
    s.delete(&[ids[0]], true)?;
    assert_eq!(s.ingest(f, &batch[..1], 100 * 86400000 + 2)?.new.len(), 1);
    s.check()
}

#[test]
fn fetch_history_and_delivery_selection() -> Result<()> {
    let dir = tempdir()?;
    let s = Store::open(dir.path().join("test.db"))?;
    let f = s.add_feed(&feed("https://example.org/feed"))?;
    let mut a = s.feed(f)?;
    a.settings = serde_json::json!({"retry_not_before":42});
    for i in 0..60 {
        a.last_fetch = Some(i);
        s.record_fetch(
            &a,
            &perch_storage::FetchRecord {
                at: i,
                status: "ok".into(),
                ..Default::default()
            },
        )?;
    }
    assert_eq!(s.feed(f)?.settings["retry_not_before"], 42);
    let attempts = s.history(f)?;
    assert_eq!(attempts.len(), 50);
    assert_eq!(attempts[0].at, 59);
    assert_eq!(attempts[49].at, 10);
    let x = s.ingest(f, &[article("x", "word <b>text</b>")], 0)?.new[0];
    assert!(
        s.ingest(f, &[article("x", "word   text")], 10)?
            .updated
            .is_empty()
    );
    s.ingest(f, &[article("x", "word <code>a b</code>")], 11)?;
    s.ingest(f, &[article("x", "word <code>a  b</code>")], 12)?;
    assert_eq!(s.article(x)?.revision, 3);
    let g = s.add_feed(&feed("https://other.example/feed"))?;
    s.ingest(
        g,
        &[article("x", "more descriptive source that will be chosen")],
        20,
    )?;
    assert_eq!(s.article(x)?.entry.feed_id, g);
    s.remove_feed(g, false)?;
    assert_eq!(s.article(x)?.entry.feed_id, f);
    assert_eq!(g, s.add_feed(&feed("https://other.example/feed"))?);
    assert_eq!(s.article(x)?.entry.feed_id, g);
    s.remove_feed(g, true)?;
    assert_eq!(s.article(x)?.entry.feed_id, f);
    s.check()
}

#[test]
fn rules_can_be_undone_without_erasing_manual_fields() -> Result<()> {
    use perch_core::{Action, Effects, Reason};
    let dir = tempdir()?;
    let s = Store::open(dir.path().join("test.db"))?;
    let f = s.add_feed(&feed("https://example.org/rss"))?;
    let id = s.ingest(f, &[article("x", "x")], 1)?.new[0];
    s.change(&[id], &Change::Star(false), 2)?;
    let effect = Effects {
        score: 90,
        starred: true,
        tags: vec!["rust".into()],
        hidden: true,
        reasons: vec![Reason {
            rule_id: "r".into(),
            source_index: 0,
            actions: Vec::<Action>::new(),
        }],
        ..Default::default()
    };
    assert!(!s.previously_matched_rule(id, "r")?);
    s.apply_effects(&[(id, effect.clone())], 3, true)?;
    assert!(s.previously_matched_rule(id, "r")?);
    assert!(!s.previously_matched_rule(id, "r' OR 1=1 --")?);
    assert!(!s.article(id)?.starred);
    assert_eq!(s.article(id)?.score, 90);
    assert!(s.documents(id, true)?[0].tags.is_empty());
    assert!(!s.documents(id, true)?[0].hidden);
    assert_eq!(s.apply_effects(&[(id, effect)], 4, true)?, 0);
    assert_eq!(s.undo()?, 1);
    assert_eq!(s.article(id)?.score, 0);
    assert!(!s.previously_matched_rule(id, "r")?);
    assert_eq!(s.redo()?, 1);
    assert!(s.article(id)?.hidden);
    Ok(())
}

#[test]
fn folder_visibility_tracks_live_descendants() -> Result<()> {
    let dir = tempdir()?;
    let s = Store::open(dir.path().join("folders.db"))?;
    let mut a = feed("https://one.example/feed");
    a.folder = "Parent/Child".into();
    a.paused = true;
    let id = s.add_feed(&a)?;
    assert_eq!(s.folders()?, ["Parent", "Parent/Child"]);
    s.remove_feed(id, false)?;
    assert!(s.folders()?.is_empty());
    assert_eq!(s.feed(id)?.folder, "Parent/Child");
    a.folder = "Other".into();
    assert_eq!(s.add_feed(&a)?, id);
    assert_eq!(s.folders()?, ["Other"]);
    assert!(s.rename_folder("Parent", "Gone").is_err());
    s.remove_feed(id, false)?;
    a.folder.clear();
    s.add_feed(&a)?;
    assert_eq!(s.feed(id)?.folder, "Other");
    s.remove_feed(id, false)?;
    s.add_feed_at(&a)?;
    assert!(s.feed(id)?.folder.is_empty());
    s.remove_feed(id, true)?;
    assert!(s.rename_folder("Other", "Gone").is_err());
    Ok(())
}

#[test]
fn folder_collision_in_archived_branch_rolls_back() -> Result<()> {
    let dir = tempdir()?;
    let s = Store::open(dir.path().join("collision.db"))?;
    let mut a = feed("https://example.test/a");
    a.folder = "Parent/Child".into();
    let id = s.add_feed(&a)?;
    let mut b = feed("https://example.test/b");
    b.folder = "Child".into();
    let hidden = s.add_feed(&b)?;
    s.remove_feed(hidden, false)?;
    assert_eq!(
        s.folder_counts()?,
        [("Parent".into(), 0, 1), ("Parent/Child".into(), 1, 0)]
    );
    let err = s.remove_folder("Parent", false).unwrap_err();
    assert!(err.to_string().contains("Rename"), "{err}");
    assert_eq!(s.feed(id)?.folder, "Parent/Child");
    assert_eq!(s.feed(hidden)?.folder, "Child");
    Ok(())
}

#[test]
fn writable_open_prunes_legacy_empty_folders_only() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("empty.db");
    drop(Store::open(&path)?);
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("INSERT INTO folders(name,norm) VALUES ('Old','old');")?;
    let count = || {
        db.query_row("SELECT COUNT(*) FROM folders", [], |row| {
            row.get::<_, i64>(0)
        })
    };
    drop(Store::reader(&path)?);
    assert_eq!(count()?, 1);
    drop(Store::open(&path)?);
    assert_eq!(count()?, 0);
    Ok(())
}

#[test]
fn removing_folder_promotes_same_named_child() -> Result<()> {
    let dir = tempdir()?;
    let s = Store::open(dir.path().join("same-name.db"))?;
    let mut f = feed("https://example.test/nested");
    f.folder = "News/News".into();
    let id = s.add_feed(&f)?;
    s.remove_folder("News", false)?;
    assert_eq!(s.feed(id)?.folder, "News");
    assert_eq!(s.folders()?, vec!["News"]);
    Ok(())
}
