//! Deterministic, test-only write faults. All fixture files are in TempDir.
use crate::{Change, Entry, Error, Feed, Result, Scalar, Store};
use std::{cell::Cell, fs};
use tempfile::tempdir;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    Commit,
    Backup,
    Restore,
    Settings,
    Rollback,
    RestoreAndRollback,
}
thread_local! {
    static NEXT: Cell<Option<Fault>> = const { Cell::new(None) };
}
pub(crate) fn point(key: Fault) -> Result<()> {
    if !NEXT.with(|v| {
        if v.get() == Some(Fault::RestoreAndRollback) && key == Fault::Restore {
            v.set(Some(Fault::Rollback));
            true
        } else if v.get() == Some(key) {
            v.take().is_some()
        } else {
            false
        }
    }) {
        return Ok(());
    }
    if key == Fault::Commit {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR_WRITE),
            None,
        )
        .into());
    }
    Err(Error::Io(std::io::ErrorKind::StorageFull.into()))
}
fn arm(key: Fault) {
    NEXT.with(|v| assert!(v.replace(Some(key)).is_none()));
}
fn populate(db: &Store, what: &str, n: usize) -> Result<Vec<i64>> {
    let f = db.add_feed(&Feed {
        url: format!("https://fault.invalid/{what}"),
        ..Default::default()
    })?;
    let rows: Vec<_> = (0..n)
        .map(|j| Entry {
            title: format!("{what} {j}"),
            external_id: Some(j.to_string()),
            ..Default::default()
        })
        .collect();
    Ok(db.ingest(f, &rows, 0)?.new)
}

#[test]
fn sqlite_full_aborts_growth_and_recovers_after_quota_released() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("full.db");
    let db = Store::open(&path)?;
    let ids = populate(&db, "original", 8)?;
    db.change(&ids[..1], &Change::Star(true), 1)?;
    let current: i64 = db.db.scalar("PRAGMA page_count", [])?;
    let free: i64 = db.db.scalar("PRAGMA freelist_count", [])?;
    assert!(free < 128, "{free} pages available");
    db.db.pragma_update(None, "max_page_count", current)?;
    let patch = Change::AddTag("x".repeat(1_048_576));
    let err = db
        .change(&ids, &patch, 2)
        .expect_err("SQLite page cap must fail");
    assert!(err.is_space_pressure(), "{err:?}");
    assert!(db.article(ids[0])?.tags.is_empty());
    assert!(db.article(ids[0])?.starred);
    db.db
        .pragma_update(None, "max_page_count", current + 10_000)?;
    assert_eq!(db.change(&ids, &Change::Read(true), 3)?, ids.len());
    let read = Store::reader(&path)?;
    assert_eq!(read.unread()?, 0);
    db.check()?;
    Ok(())
}

#[test]
fn write_io_failure_aborts_all_changes_at_commit() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("wal.db");
    let db = Store::open(&path)?;
    let ids = populate(&db, "original", 3)?;
    let mode: String = db.db.scalar("PRAGMA journal_mode", [])?;
    assert_eq!(mode, "wal");
    arm(Fault::Commit);
    let err = db
        .change(&ids, &Change::Read(true), 4)
        .expect_err("Injected write I/O failure");
    assert!(err.is_durability_failure());
    assert!(!err.is_space_pressure());
    drop(db);
    let db = Store::open(path)?;
    assert_eq!(db.unread()?, 3);
    assert_eq!(db.undo()?, 0);
    assert_eq!(db.change(&ids, &Change::Read(true), 5)?, 3);
    db.check()
}

#[test]
fn backup_and_restore_faults_preserve_previous_profile() -> Result<()> {
    let dir = tempdir()?;
    let src = Store::open(dir.path().join("source.db"))?;
    populate(&src, "incoming", 3)?;
    let source_config = dir.path().join("source");
    let target_config = dir.path().join("target");
    fs::create_dir(&source_config)?;
    fs::create_dir(&target_config)?;
    fs::write(source_config.join("config.toml"), "before = false\n")?;
    fs::write(
        target_config.join("config.toml"),
        "before = true\n# local\n",
    )?;
    let copy = dir.path().join("archive.db");
    arm(Fault::Backup);
    let err = src.backup_profile(&copy, &source_config).unwrap_err();
    assert!(err.is_space_pressure());
    assert!(!copy.try_exists()?);
    src.backup_profile(&copy, &source_config)?;
    let dst = Store::open(dir.path().join("destination.db"))?;
    let id = populate(&dst, "existing", 1)?[0];
    dst.change(&[id], &Change::Star(true), 1)?;
    for fault in [Fault::Settings, Fault::Restore] {
        arm(fault);
        let err = dst.restore_profile(&copy, &target_config).unwrap_err();
        assert!(err.is_space_pressure());
        assert!(dst.article(id)?.starred);
        assert_eq!(dst.stats()?.articles, 1);
        assert_eq!(
            fs::read_to_string(target_config.join("config.toml"))?,
            "before = true\n# local\n"
        );
    }
    dst.restore_profile(&copy, &target_config)?;
    assert_eq!(dst.stats()?.articles, 3);
    assert!(!dst.article(id)?.starred);
    dst.check()
}

#[test]
fn migration_ddl_failure_rolls_back_and_keeps_recovery_copy() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("migrate.db");
    let sql = rusqlite::Connection::open(&path)?;
    sql.execute_batch(include_str!("../migrations/001.sql"))?;
    sql.execute_batch(
        "PRAGMA application_id=0x50455243; PRAGMA user_version=1;
        CREATE TABLE short_search(guard TEXT); INSERT INTO short_search VALUES('original');",
    )?;
    drop(sql);
    assert!(Store::open(&path).is_err());
    let sql = rusqlite::Connection::open(&path)?;
    assert_eq!(sql.scalar::<i64, _>("PRAGMA user_version", [])?, 1);
    assert!(
        !sql.prepare("SELECT 1 FROM sqlite_schema WHERE name='article_search'")?
            .exists([])?
    );
    assert_eq!(
        sql.scalar::<String, _>("SELECT guard FROM short_search", [])?,
        "original"
    );
    let guard = fs::read_dir(dir.path())?
        .flatten()
        .find(|f| f.file_name().to_string_lossy().contains("before-migration"))
        .unwrap();
    let safety = rusqlite::Connection::open_with_flags(
        guard.path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    assert_eq!(
        safety.scalar::<String, _>("SELECT guard FROM short_search", [])?,
        "original"
    );
    sql.execute("DROP TABLE short_search", [])?;
    drop(sql);
    Store::open(path)?.check()
}

#[test]
fn mid_transaction_cancel_restores_preexisting_states() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let dir = tempdir()?;
    let db = Store::open(dir.path().join("cancel.db"))?;
    let ids = populate(&db, "cancel", 5)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let result = db.write_with_cancel(cancel, |raw, cancel| {
        raw.execute(
            "UPDATE article_states SET read_at=18 WHERE article_id=?",
            [ids[0]],
        )?;
        cancel.store(true, Ordering::Relaxed);
        Ok(())
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(db.unread()?, 5);
    assert_eq!(db.change(&ids, &Change::Read(true), 20)?, 5);
    Ok(())
}

#[test]
fn failed_compensation_quarantines_live_and_reopened_writer() -> Result<()> {
    let temp = tempdir()?;
    let source_config = temp.path().join("source-config");
    let dest_config = temp.path().join("dest-config");
    fs::create_dir_all(&source_config)?;
    fs::create_dir_all(&dest_config)?;
    for name in ["config.toml", "keymap.toml"] {
        fs::write(source_config.join(name), "incoming = true\n")?;
        fs::write(dest_config.join(name), "previous = true\n")?;
    }
    let source = Store::open(temp.path().join("source.db"))?;
    populate(&source, "new", 2)?;
    let archive = temp.path().join("archive.db");
    source.backup_profile(&archive, &source_config)?;
    let destination = temp.path().join("dest.db");
    let live = Store::open(&destination)?;
    let ids = populate(&live, "previous", 1)?;
    arm(Fault::RestoreAndRollback);
    assert!(matches!(
        live.restore_profile(archive, &dest_config),
        Err(Error::RestoreInterrupted)
    ));
    assert!(matches!(
        live.change(&ids, &Change::Read(true), 1),
        Err(Error::RestoreInterrupted)
    ));
    assert!(matches!(
        Store::open(&destination),
        Err(Error::RestoreInterrupted)
    ));
    let marker = Store::restore_marker_path(&destination);
    let contents = fs::read_to_string(&marker)?;
    let basename = contents.trim_end();
    assert!(basename.starts_with("dest.db.before-restore-"));
    assert!(!basename.contains(['/', '\\']));
    let safety = temp.path().join(basename);
    assert!(safety.is_file());
    // Rollback of keymap failed; config was still independently restored.
    assert_eq!(
        fs::read_to_string(dest_config.join("config.toml"))?,
        "previous = true\n"
    );
    assert_eq!(
        fs::read_to_string(dest_config.join("keymap.toml"))?,
        "incoming = true\n"
    );
    assert_eq!(Store::reader(&destination)?.unread()?, 1);
    let recovery = Store::open(temp.path().join("recovery.db"))?;
    let new_config = temp.path().join("recovery-config");
    recovery.restore_profile(safety, &new_config)?;
    assert_eq!(
        fs::read_to_string(new_config.join("keymap.toml"))?,
        "previous = true\n"
    );
    assert_eq!(recovery.unread()?, 1);
    assert!(marker.exists());
    Ok(())
}
