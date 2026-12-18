//! Durable SQLite storage for Perch. Use one writer and a reader per worker.
//!
//! ```
//! # fn main() -> perch_storage::Result<()> {
//! let tmp = tempfile::tempdir()?;
//! let store = perch_storage::Store::open(tmp.path().join("perch.db"))?;
//! assert_eq!(store.unread()?, 0);
//! # Ok(()) }
//! ```
mod backup;
#[cfg(test)]
mod fault;
mod feeds;
mod ingest;
mod models;
mod order_keys;
mod query;
mod state;

pub use models::*;
pub use query::{ListSnapshot, SnapshotRow, SnapshotTiming};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A storage operation succeeded or returned a diagnostic without article content.
pub type Result<T> = std::result::Result<T, Error>;

/// Error classes callers can distinguish without parsing messages.
#[derive(thiserror::Error, Debug)]
pub enum Error {
    /// Database error. Never include bound parameters in diagnostics.
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    /// Filesystem access failed.
    #[error("Storage I/O: {0}")]
    Io(#[from] std::io::Error),
    /// A serialized value was invalid.
    #[error("Invalid stored JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Invalid input or incompatible data.
    #[error("{0}")]
    Invalid(&'static str),
    /// The expression could not be compiled.
    #[error("{0}")]
    Search(String),
    /// Cancelled, no changes committed.
    #[error("Cancelled")]
    Cancelled,
    /// The browse exceeded its wall-time budget. No complete snapshot is available.
    #[error("List build exceeded its time limit; narrow the search and try again")]
    SnapshotTimeout,
    /// The temporary browse database could not grow within its quota or available space.
    #[error("List build ran out of temporary space; free space or narrow the search and try again")]
    SnapshotSpace,
    /// The proposed write is too large for retained Undo history. No rows were changed.
    #[error("Undo needs {required} bytes, exceeding the {limit}-byte limit; no changes saved")]
    UndoBudgetExceeded {
        /// Bytes required by the planned change.
        required: u64,
        /// Available bytes for one operation.
        limit: u64,
    },
    /// Listing exceeds the caller's row or metadata budget; no partial result is returned.
    #[error("List result exceeds its size budget")]
    ListBudgetExceeded,
    /// An interrupted restore may have left database and configuration versions mixed.
    #[error(
        "An interrupted restore blocked writes. Keep the original profile and restore the safety snapshot named in the .restore-in-progress marker into a new empty profile"
    )]
    RestoreInterrupted,
    /// The original value was changed independently.
    #[error("Conflicting change; history was not replayed")]
    Conflict,
}

impl Error {
    /// Whether an operating-system or SQLite failure explicitly denotes a full device.
    pub fn is_space_pressure(&self) -> bool {
        matches!(self, Self::Sql(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::DiskFull)
            || matches!(self, Self::Io(e) if e.kind()==std::io::ErrorKind::StorageFull)
    }

    /// Whether the issue may prevent a durable write or checkpoint.
    pub fn is_durability_failure(&self) -> bool {
        self.is_space_pressure()
            || matches!(self, Self::RestoreInterrupted)
            || matches!(
                self,
                Self::Sql(rusqlite::Error::SqliteFailure(e, _))
                    if e.code == rusqlite::ErrorCode::SystemIoFailure
            )
    }
}

/// SQLite handle. Prefer a separate read-only connection for live searches.
pub struct Store {
    db: Connection,
    path: PathBuf,
    readonly: bool,
    restore_incomplete: std::cell::Cell<bool>,
    signal: Signal,
}

const APP_ID: i64 = 0x50455243;
const SCHEMA: i64 = 5;
const MIGRATIONS: [&str; 5] = [
    include_str!("../migrations/001.sql"),
    include_str!("../migrations/002.sql"),
    include_str!("../migrations/003.sql"),
    include_str!("../migrations/004.sql"),
    include_str!("../migrations/005.sql"),
];

fn version(db: &Connection) -> Result<i64> {
    let v: i64 = db.scalar("PRAGMA user_version", [])?;
    let app: i64 = db.scalar("PRAGMA application_id", [])?;
    if v > SCHEMA {
        return Err(Error::Invalid("Database requires a newer version of Perch"));
    }
    if v < 0
        || (v == 0
            && (app != 0
                || db.scalar::<bool, _>("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [])?))
        || (v > 0 && app != APP_ID)
    {
        return Err(Error::Invalid("Not a Perch database"));
    }
    Ok(v)
}

fn configure(db: &Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA cache_size=-16384;",
    )?;
    db.set_prepared_statement_cache_capacity(96);
    order_keys::register(db)?;
    Ok(())
}

impl Store {
    /// Get the adjacent marker path for an interrupted restore.
    ///
    /// It identifies the safety snapshot by basename. Never remove this marker to
    /// resume writes against a possibly mixed profile.
    pub fn restore_marker_path(db: impl AsRef<Path>) -> PathBuf {
        let db = db.as_ref();
        let mut name = db.file_name().unwrap_or_default().to_os_string();
        name.push(".restore-in-progress");
        db.with_file_name(name)
    }

    fn reject_pending_restore(path: &Path) -> Result<()> {
        match std::fs::symlink_metadata(Self::restore_marker_path(path)) {
            Ok(_) => Err(Error::RestoreInterrupted),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Open a local profile, create missing directories, and migrate with a safety copy.
    ///
    /// # Errors
    /// Rejects incompatible, unavailable or unrelated databases.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::connect(path.as_ref(), false, None)
    }

    /// Open a writer while reporting fixed startup stage boundaries. The
    /// observer must return promptly and must not open the same profile.
    ///
    /// # Errors
    /// Returns the same storage and migration errors as [Self::open].
    pub fn open_observed(path: impl AsRef<Path>, marker: fn(&'static str)) -> Result<Self> {
        Self::connect(path.as_ref(), false, Some(marker))
    }

    /// Open an existing database without creating or migrating data.
    ///
    /// # Errors
    /// Fails for a missing, inaccessible or incompatible database.
    pub fn reader(path: impl AsRef<Path>) -> Result<Self> {
        Self::connect(path.as_ref(), true, None)
    }

    /// Verify an existing profile before explicitly resuming writes.
    /// Supported legacy databases pass this read-only check without being
    /// opened as live readers. Their normal writer open still requires a
    /// validated safety copy before any migration.
    ///
    /// # Errors
    /// Rejects unknown, corrupt, incompatible or interrupted profiles.
    pub fn check_for_resume(path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        Self::reject_pending_restore(path)?;
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        configure(&db)?;
        match version(&db)? {
            0 => Err(Error::Invalid("Not a Perch database")),
            SCHEMA => backup::validate(&db),
            _ => {
                if db.scalar::<String, _>("PRAGMA integrity_check", [])? != "ok"
                    || db.prepare("PRAGMA foreign_key_check")?.exists([])?
                {
                    return Err(Error::Invalid("Profile integrity check failed"));
                }
                Ok(())
            }
        }
    }

    fn connect(path: &Path, readonly: bool, marker: Option<fn(&'static str)>) -> Result<Self> {
        let mark = |stage| {
            if let Some(callback) = marker {
                callback(stage);
            }
        };
        mark("sqlite_open_begin");
        let mut db = if readonly {
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?
        } else {
            Self::reject_pending_restore(path)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            )?
        };
        mark("sqlite_open_handle");
        configure(&db)?;
        let old = version(&db)?;
        mark("sqlite_schema_checked");
        if readonly {
            if old != SCHEMA {
                return Err(Error::Invalid("Database migration required"));
            }
            db.execute_batch("PRAGMA query_only=ON;")?;
        } else {
            if old > 0 && old < SCHEMA {
                backup::safety_copy(&db, path, "migration", marker)?;
            }
            db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=1000; PRAGMA journal_size_limit=33554432;")?;
            mark("sqlite_wal_ready");
            if old < SCHEMA {
                mark("sqlite_migration_begin");
                let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
                let current = version(&tx)?;
                for (i, migration) in MIGRATIONS.iter().enumerate().skip(current as usize) {
                    tx.execute_batch(migration)?;
                    tx.pragma_update(None, "application_id", APP_ID)?;
                    tx.pragma_update(None, "user_version", (i + 1) as i64)?;
                }
                if current == 1 {
                    query::reindex(&tx)?;
                }
                if (1..4).contains(&current) {
                    order_keys::fill(&tx)?;
                }
                #[cfg(test)]
                fault::point(fault::Fault::Commit)?;
                tx.commit()?;
                mark("sqlite_migration_complete");
            }
            if db.prepare("SELECT 1 FROM folders WHERE NOT EXISTS (SELECT 1 FROM feeds WHERE folder_id=folders.id) AND NOT EXISTS (SELECT 1 FROM folders child WHERE child.parent_id=folders.id)")?.exists([])? { let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;feeds::prune_folders(&tx)?;tx.commit()?;}
        }
        let signal = Signal::default();
        let check = signal.clone();
        db.progress_handler(
            1024,
            Some(move || {
                check.lock().is_ok_and(|flag| {
                    flag.as_ref()
                        .is_some_and(|(flag, end): &(Arc<AtomicBool>, Option<Instant>)| {
                            flag.load(std::sync::atomic::Ordering::Relaxed)
                                || end.is_some_and(|end| Instant::now() >= end)
                        })
                })
            }),
        )?;
        mark("sqlite_connection_ready");
        Ok(Self {
            db,
            path: path.to_path_buf(),
            readonly,
            restore_incomplete: std::cell::Cell::new(false),
            signal,
        })
    }

    /// Commit a sequence of domain operations as one durable transaction. Individual
    /// edits are protected by nested savepoints. Do not perform external side effects
    /// or administrative tasks such as profile restoration inside the closure.
    ///
    /// # Errors
    /// Returns the original closure error on rollback, or an opening/commit error.
    pub fn atomic<T, E: From<Error>>(
        &self,
        operation: impl FnOnce(&Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let tx = self.write()?;
        let value = operation(self)?;
        tx.commit()?;
        Ok(value)
    }

    /// Keep several related reads on one SQLite snapshot. The closure must
    /// not write or retain a cursor after returning.
    ///
    /// # Errors
    /// Propagates a read or transaction error.
    pub fn read_snapshot<T, E: From<Error>>(
        &self,
        operation: impl FnOnce(&Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        if !self.db.is_autocommit() {
            return operation(self);
        }
        let tx = self.db.unchecked_transaction().map_err(Error::from)?;
        let result = operation(self)?;
        tx.commit().map_err(Error::from)?;
        Ok(result)
    }

    fn write_with_cancel<T>(
        &self,
        cancel: Arc<AtomicBool>,
        operation: impl FnOnce(&Connection, &AtomicBool) -> Result<T>,
    ) -> Result<T> {
        use std::sync::atomic::Ordering;
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let tx = self.write()?;
        *self.signal.lock().map_err(|_| Error::Cancelled)? = Some((cancel.clone(), None));
        let result = operation(&tx, &cancel);
        // Clear the progress hook's cancellation signal before an explicit commit
        // or automatic rollback. Neither terminal operation should be interrupted.
        *self.signal.lock().map_err(|_| Error::Cancelled)? = None;
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let result = result?;
        tx.commit()?;
        Ok(result)
    }

    fn write(&self) -> Result<Write<'_>> {
        if self.restore_incomplete.get() {
            return Err(Error::RestoreInterrupted);
        }
        if self.readonly {
            return Err(Error::Invalid("Read-only profile"));
        }
        let outer = self.db.is_autocommit();
        self.db.execute_batch(if outer {
            "BEGIN IMMEDIATE"
        } else {
            "SAVEPOINT perch_write"
        })?;
        Ok(Write {
            db: &self.db,
            outer,
            committed: false,
        })
    }

    /// Check page integrity, foreign keys, article ownership and index coverage.
    ///
    /// # Errors
    /// Returns a diagnostic if an invariant fails.
    pub fn check(&self) -> Result<()> {
        backup::validate(&self.db)
    }

    /// Check integrity on this connection and interrupt the SQLite scan if cancelled.
    ///
    /// # Errors
    /// Returns [Error::Cancelled] or an integrity diagnostic.
    pub fn check_with_cancel(&self, cancel: Arc<AtomicBool>) -> Result<()> {
        use std::sync::atomic::Ordering;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        *self.signal.lock().map_err(|_| Error::Cancelled)? = Some((cancel.clone(), None));
        let result = self.check();
        *self.signal.lock().map_err(|_| Error::Cancelled)? = None;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        result
    }

    /// Refresh SQLite planner statistics, compact FTS segments and checkpoint the WAL.
    ///
    /// # Errors
    /// Returns the first failed maintenance step.
    pub fn optimize(&self) -> Result<()> {
        let tx = self.write()?;
        tx.execute_batch(
            "INSERT INTO article_search(article_search) VALUES('optimize');
            INSERT INTO short_search(short_search) VALUES('optimize'); PRAGMA optimize;",
        )?;
        tx.commit()?;
        self.db.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")?;
        Ok(())
    }

    /// Count live records and allocated database bytes (excluding temporary WAL).
    ///
    /// # Errors
    /// Returns an error on read failure.
    pub fn stats(&self) -> Result<Stats> {
        let db = &self.db;
        Ok(Stats {
            feeds: db.scalar("SELECT count(*) FROM feeds", [])?,
            articles: db.scalar("SELECT count(*) FROM articles", [])?,
            entries: db.scalar("SELECT count(*) FROM feed_entries", [])?,
            unread: self.unread()?,
            bytes: db.scalar(
                "SELECT page_size*page_count FROM pragma_page_size,pragma_page_count",
                [],
            )?,
            version: version(db)?,
        })
    }
}
use std::sync::{Arc, Mutex, atomic::AtomicBool};
type Signal = Arc<Mutex<Option<(Arc<AtomicBool>, Option<Instant>)>>>;
trait Scalar {
    fn scalar<T: rusqlite::types::FromSql, P: rusqlite::Params>(
        &self,
        sql: &str,
        params: P,
    ) -> rusqlite::Result<T>;
}
impl Scalar for Connection {
    fn scalar<T: rusqlite::types::FromSql, P: rusqlite::Params>(
        &self,
        sql: &str,
        params: P,
    ) -> rusqlite::Result<T> {
        self.prepare_cached(sql)?
            .query_row(params, |row| row.get(0))
    }
}

struct Write<'a> {
    db: &'a Connection,
    outer: bool,
    committed: bool,
}
impl std::ops::Deref for Write<'_> {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        self.db
    }
}
impl Write<'_> {
    fn commit(mut self) -> Result<()> {
        #[cfg(test)]
        if self.outer {
            fault::point(fault::Fault::Commit)?;
        }
        self.db.execute_batch(if self.outer {
            "COMMIT"
        } else {
            "RELEASE perch_write"
        })?;
        self.committed = true;
        Ok(())
    }
}
impl Drop for Write<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.db.execute_batch(if self.outer {
                "ROLLBACK"
            } else {
                "ROLLBACK TO perch_write; RELEASE perch_write"
            });
        }
    }
}
