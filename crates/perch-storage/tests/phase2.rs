use perch_storage::{Change, Entry, Error, Feed, Result, Store};
use std::sync::{Arc, atomic::AtomicBool};
use tempfile::tempdir;

fn feed(db: &Store, settings: serde_json::Value) -> Result<i64> {
    db.add_feed(&Feed {
        url: "https://p2.invalid/feed".into(),
        settings,
        ..Default::default()
    })
}
fn entries(db: &Store, feed: i64, count: usize) -> Result<Vec<i64>> {
    Ok(db
        .ingest(
            feed,
            &(0..count)
                .map(|n| Entry {
                    external_id: Some(n.to_string()),
                    title: format!("Generated {n}"),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
            0,
        )?
        .new)
}
#[test]
fn retention_precedence_and_protection_matrix() -> Result<()> {
    use serde_json::{Value, json};
    let day = 86_400_000;
    for (settings, days, cap, count, removed) in [
        (json!({"retention_days":30}), None, None, 12, 5),
        (json!({"retention_days":null}), Some(90), None, 12, 0),
        (json!({}), Some(90), None, 12, 5),
        (json!({"max_articles":100}), None, None, 110, 5),
        (json!({"max_articles":null}), None, Some(1000), 1010, 0),
        (json!({}), None, None, 12, 0),
    ] {
        let tmp = tempdir()?;
        let db = Store::open(tmp.path().join("retention.db"))?;
        let f = feed(&db, settings)?;
        let ids = entries(&db, f, count)?;
        db.change(&ids[1..], &Change::Read(true), day)?;
        db.change(&ids[..1], &Change::Hide(true), day)?;
        db.change(&ids[1..2], &Change::Star(true), day)?;
        db.change(&ids[2..3], &Change::Later(true), day)?;
        db.ingest(
            f,
            &[Entry {
                external_id: Some("3".into()),
                title: "Revision".into(),
                ..Default::default()
            }],
            3,
        )?;
        db.change(&ids[4..5], &Change::AddTag("manual".into()), day)?;
        if count == 12 {
            db.change(&ids[10..], &Change::Read(false), day * 100)?;
        }
        assert_eq!(db.prune(day * 120, days, cap)?, removed);
        for id in &ids[..5] {
            assert!(db.article(*id).is_ok());
        }
        assert_eq!(db.stats()?.articles as usize, count - removed);
        db.check()?;
    }
    // Malformed overrides must not be interpreted as deliberately unlimited.
    let tmp = tempdir()?;
    let db = Store::open(tmp.path().join("invalid.db"))?;
    feed(
        &db,
        Value::Object(serde_json::Map::from_iter([(
            "retention_days".into(),
            Value::Bool(false),
        )])),
    )?;
    assert!(db.prune(day, None, None).is_err());
    Ok(())
}
#[test]
fn cancelled_preflight_and_execution_preserve_history() -> Result<()> {
    let tmp = tempdir()?;
    let db = Store::open(tmp.path().join("changes.db"))?;
    let f = feed(&db, Default::default())?;
    let ids = entries(&db, f, 4)?;
    db.change(&ids[0..1], &Change::Star(true), 1)?;
    db.undo()?;
    let plan = db.plan_change(&[ids[1], ids[1], ids[2]], &Change::HideRead, 2)?;
    assert_eq!((plan.selected, plan.changed), (2, 2));
    assert!(plan.fits_undo());
    assert!(plan.undo_bytes > 0);
    let reader = Store::reader(tmp.path().join("changes.db"))?;
    assert_eq!(
        reader.plan_change(&[ids[1], ids[1], ids[2]], &Change::HideRead, 2)?,
        plan
    );
    assert!(reader.change(&ids, &Change::HideRead, 2).is_err());
    for id in &ids {
        assert!(db.article(*id)?.read_at.is_none());
    }
    let signal = Arc::new(AtomicBool::new(true));
    assert!(matches!(
        db.plan_change_with_cancel(&ids, &Change::Star(true), 3, signal.clone()),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        db.change_with_cancel(&ids, &Change::Star(true), 3, signal.clone()),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        db.change_untracked_with_cancel(&ids, &Change::Star(true), 3, signal),
        Err(Error::Cancelled)
    ));
    assert_eq!(db.redo()?, 1);
    assert!(!db.article(ids[1])?.starred);
    assert!(
        db.change_untracked(&[ids[1], 9], &Change::HideRead, 9)
            .is_err()
    );
    assert!(db.article(ids[1])?.read_at.is_none());
    assert_eq!(
        db.change_untracked(&[ids[1], ids[1]], &Change::HideRead, 9)?,
        1
    );
    // Disjoint retained history is still replayable. The confirmed mutation is not.
    assert_eq!(db.undo()?, 1);
    assert_eq!(db.undo()?, 0);
    assert_eq!(db.article(ids[1])?.read_at, Some(9));
    assert!(db.article(ids[1])?.hidden);
    Ok(())
}

#[test]
fn mixed_tag_edit_and_delete_cancellation() -> Result<()> {
    let tmp = tempdir()?;
    let db = Store::open(tmp.path().join("mixed.db"))?;
    let f = feed(&db, Default::default())?;
    let ids = entries(&db, f, 2)?;
    db.change(&ids[..1], &Change::AddTag("old".into()), 1)?;
    let patch = Change::PatchTags(vec![
        ("old".into(), false),
        ("Ｃ＃".into(), true),
        ("ニュース".into(), true),
    ]);
    let preview = db.plan_change(&ids, &patch, 2)?;
    assert_eq!(preview.changed, 2);
    assert_eq!(db.article(ids[0])?.tags, ["old"]);
    assert_eq!(db.change(&ids, &patch, 2)?, 2);
    assert_eq!(db.article(ids[0])?.tags, ["c#", "ニュース"]);
    assert_eq!(db.undo()?, 2);
    assert_eq!(db.article(ids[0])?.tags, ["old"]);
    assert!(db.article(ids[1])?.tags.is_empty());
    let cancelled = Arc::new(AtomicBool::new(true));
    assert!(matches!(
        db.delete_with_cancel(&ids, false, cancelled),
        Err(Error::Cancelled)
    ));
    assert_eq!(db.stats()?.articles, 2);
    let reader = Store::reader(tmp.path().join("mixed.db"))?;
    assert_eq!(db.delete(&ids[..1], false)?, 1);
    let cancel = AtomicBool::new(false);
    assert_eq!(
        reader.filter_existing_ids(&[3, ids[1], ids[0], ids[1]], &cancel)?,
        [ids[1], ids[1]]
    );
    let stopped = AtomicBool::new(true);
    assert!(matches!(
        reader.filter_existing_ids(&ids, &stopped),
        Err(Error::Cancelled)
    ));
    assert!(Error::Io(std::io::ErrorKind::StorageFull.into()).is_space_pressure());
    Ok(())
}

#[test]
fn opt_in_backup_and_restore_ui_and_history() -> Result<()> {
    use perch_storage::ProfileBackupOptions;
    let tmp = tempdir()?;
    let db = Store::open(tmp.path().join("source.db"))?;
    let f = feed(&db, Default::default())?;
    let id = entries(&db, f, 1)?[0];
    db.change(&[id], &Change::Star(true), 2)?;
    let config = tmp.path().join("cfg");
    let view = tmp.path().join("view-v1.json");
    std::fs::write(
        &view,
        r#"{"version":1,"sort":"title","offset":10,"focus":"articles","fixed_side":null,"fixed_right":40}"#,
    )?;
    let snapshot = tmp.path().join("snapshot.db");
    db.backup_profile_with_options(
        &snapshot,
        &config,
        ProfileBackupOptions {
            include_history: true,
            ui_state: Some(&view),
        },
    )?;
    let restored = Store::open(tmp.path().join("restored.db"))?;
    let restored_view = tmp.path().join("other/view-v1.json");
    restored.restore_profile_with_state_checked(
        snapshot,
        config.clone(),
        Some(&restored_view),
        |_| Ok(()),
    )?;
    assert_eq!(restored.undo()?, 1);
    assert!(!restored.article(id)?.starred);
    assert!(std::fs::read_to_string(&restored_view)?.contains("\"title\""));
    std::fs::write(&view, r#"{"version":1,"search":"DO-NOT-ARCHIVE"}"#)?;
    let rejected = tmp.path().join("rejected.db");
    assert!(
        db.backup_profile_with_options(
            &rejected,
            config,
            ProfileBackupOptions {
                include_history: false,
                ui_state: Some(&view)
            }
        )
        .is_err()
    );
    assert!(!rejected.exists());
    Ok(())
}

#[test]
fn undo_stack_caps_history_at_one_hundred_operations() -> Result<()> {
    let dir = tempdir()?;
    let db = Store::open(dir.path().join("undo-cap.db"))?;
    let feed = feed(&db, Default::default())?;
    let ids = entries(&db, feed, 1)?;
    for step in 0..105 {
        db.change(&ids, &Change::Star(step % 2 == 0), step)?;
    }
    for _ in 0..100 {
        assert_eq!(db.undo()?, 1);
    }
    assert_eq!(db.undo()?, 0);
    assert!(db.article(ids[0])?.starred);
    db.change(&ids, &Change::Later(true), 200)?;
    assert_eq!(db.redo()?, 0);
    db.check()
}

#[test]
fn stale_restore_marker_blocks_writers_but_not_readonly_recovery() -> Result<()> {
    let tmp = tempdir()?;
    let path = tmp.path().join("perch.db");
    let store = Store::open(&path)?;
    let f = feed(&store, Default::default())?;
    let ids = entries(&store, f, 1)?;
    let snapshot = tmp.path().join("perch.db.before-restore-123.db");
    store.backup(&snapshot)?;
    let marker = Store::restore_marker_path(&path);
    std::fs::write(&marker, "perch.db.before-restore-123.db\n")?;
    assert!(matches!(Store::open(&path), Err(Error::RestoreInterrupted)));
    assert!(matches!(
        store.restore(&snapshot),
        Err(Error::RestoreInterrupted)
    ));
    assert_eq!(
        Store::reader(&path)?.article(ids[0])?.entry.title,
        "Generated 0"
    );
    let empty = Store::open(tmp.path().join("empty.db"))?;
    empty.restore(&snapshot)?;
    assert_eq!(empty.stats()?.articles, 1);
    assert!(marker.exists());
    assert!(!Store::restore_marker_path(tmp.path().join("empty.db")).exists());
    assert!(snapshot.exists());
    Ok(())
}
