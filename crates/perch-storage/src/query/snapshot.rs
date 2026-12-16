//! Materialize ordered IDs and public field labels in a bounded, private
//! SQLite scratch database. No article text, URLs, or profile WAL pages travel
//! with the snapshot; fresh metadata is read when a page becomes visible.
#[cfg(test)]
mod tests;

use super::{ENTRY, Projection, SOURCES, STATE, ScanTuning, TAGS, article, scan_active};
use crate::{Article, Error, Result, SearchOptions, Store};
use rusqlite::{Connection, params_from_iter};
use std::{
    cell::Cell,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const SCAN_BUDGET: Duration = Duration::from_secs(60);
const INSERT_CHUNK: usize = 128;
const SLOT_COLUMNS: usize = 5;
const PAGE_CHUNK: usize = 256;
const MAX_PAGE: usize = 1024;
const SCHEMA: &str = "PRAGMA cache_size=-2048; PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;
    CREATE TABLE slots (
        position INTEGER PRIMARY KEY,
        article_id INTEGER UNIQUE NOT NULL,
        delivery_id INTEGER NOT NULL,
        cutoff_ms INTEGER NOT NULL,
        flags INTEGER NOT NULL
    );";

const FIELDS: [&str; 10] = [
    "title", "summary", "body", "author", "url", "domain", "feed", "folder", "feedtag", "tag",
];

fn pack(fields: &[&str]) -> i64 {
    fields.iter().rev().fold(0, |code, field| {
        FIELDS
            .iter()
            .position(|name| name == field)
            .map_or(code, |i| (code << 4) | (i as i64 + 1))
    })
}

fn unpack(mut code: i64) -> Vec<String> {
    let mut out = Vec::new();
    while code != 0 {
        let nibble = code & 15;
        if let Some(field) = FIELDS.get(nibble.wrapping_sub(1) as usize) {
            out.push((*field).into());
        }
        code >>= 4;
    }
    out
}

fn ensure_active(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn insert_sql(slots: usize) -> String {
    let values = std::iter::repeat_n("(?,?,?,?,?)", slots)
        .collect::<Vec<_>>()
        .join(",");
    format!("INSERT INTO slots(position,article_id,delivery_id,cutoff_ms,flags) VALUES {values}")
}

fn read_ordinal(index: i64) -> Result<usize> {
    usize::try_from(index).map_err(|_| Error::Invalid("Invalid browse ordinal"))
}

fn ordinal(index: usize) -> i64 {
    i64::try_from(index).unwrap_or(i64::MAX)
}

/// One stable browse slot with current metadata. A permanently deleted article
/// is a placeholder, not silently replaced by a new row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotRow {
    /// Zero-based index in the frozen view, including placeholders.
    pub index: usize,
    /// Current metadata of the selected delivery or its replacement; body,
    /// summary and attachments are always omitted. Deleted rows retain only ID.
    pub article: Article,
    /// This article no longer exists; exclude it from mutations.
    pub removed: bool,
}

/// A frozen ordered view over logical articles. It contains only identifiers
/// and small derived hints, not UI rows. Its private, automatically deleted
/// database lives outside the profile and does not pin a reader on the main WAL.
/// Drop it when leaving the view or replacing it after a reload.
pub struct ListSnapshot {
    db: Connection,
    total: usize,
}

/// Coarse storage timings for a completed snapshot. Values never include query
/// text, URLs, profile paths, or result contents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SnapshotTiming {
    /// Elapsed time until the prepared scan is ready to step.
    pub prepare: Duration,
    /// Elapsed time to the first verified match, if any.
    pub first_match: Option<Duration>,
    /// Elapsed time when the prefix is hydrated and ready for delivery.
    pub prefix_ready: Option<Duration>,
    /// Time spent batch-loading first-page metadata.
    pub hydrate_prefix: Duration,
    /// Elapsed time once matching and ordered profile scanning are complete.
    pub scan: Duration,
    /// Time spent in scratch insertion and commit (overlaps scan).
    pub scratch_write: Duration,
    /// Elapsed time at final complete snapshot.
    pub total: Duration,
}

#[derive(Clone, Copy)]
struct SnapshotBudget {
    duration: Duration,
    pages: i64,
}

impl Default for SnapshotBudget {
    fn default() -> Self {
        Self {
            duration: SCAN_BUDGET,
            pages: 65536,
        }
    }
}

type Slot = (usize, i64, i64, i64);

#[cfg(test)]
thread_local! {
    // Use an actual failed SQLite open at a fixture path, never process-wide
    // environment mutation or a fault mechanism in a production executable.
    static SCRATCH_PATH: std::cell::RefCell<Option<std::path::PathBuf>> = const {
        std::cell::RefCell::new(None)
    };
}

fn open_scratch() -> rusqlite::Result<Connection> {
    #[cfg(test)]
    if let Some(path) = SCRATCH_PATH.with(|path| path.borrow_mut().take()) {
        return Connection::open(path);
    }
    Connection::open("")
}

fn snapshot_error(error: Error) -> Error {
    if error.is_space_pressure() {
        Error::SnapshotSpace
    } else {
        error
    }
}

impl Store {
    /// Capture an entire view in one SQLite read snapshot. Ignores options'
    /// cursor, page limit and body projection. Run on a dedicated reader.
    ///
    /// # Errors
    /// Returns parse and storage errors; [Error::Cancelled], [Error::SnapshotTimeout]
    /// and [Error::SnapshotSpace] are distinct. An incomplete capture never succeeds.
    ///
    /// ~~~
    /// # fn main() -> perch_storage::Result<()> {
    /// use perch_storage::{SearchOptions, Store};
    /// let tmp = tempfile::tempdir()?;
    /// let store = Store::open(tmp.path().join("test.sqlite"))?;
    /// let view = store.snapshot(&SearchOptions::default(), Default::default())?;
    /// assert_eq!(view.total(), 0);
    /// # Ok(()) }
    /// ~~~
    pub fn snapshot(
        &self,
        options: &SearchOptions,
        cancel: Arc<AtomicBool>,
    ) -> Result<ListSnapshot> {
        self.snapshot_progressive(options, cancel, 0, |_| Ok(()))
    }

    /// Capture ordered membership while delivering its first metadata window.
    /// The callback fires once when that prefix is verified, or with a short
    /// (possibly empty) prefix at end of scan. Prefix 0 disables the callback.
    /// It runs on the caller's dedicated builder and must return promptly.
    /// The early window and final ordinals share one SQLite read snapshot.
    /// Only the returned final object authorizes range or bulk operations.
    ///
    /// # Errors
    /// See [Self::snapshot]. Prefixes above 1,024 or a callback error are rejected.
    pub fn snapshot_progressive(
        &self,
        options: &SearchOptions,
        cancel: Arc<AtomicBool>,
        prefix: usize,
        ready: impl FnOnce(Vec<SnapshotRow>) -> Result<()>,
    ) -> Result<ListSnapshot> {
        self.snapshot_build(
            options,
            cancel,
            prefix,
            ready,
            SnapshotBudget::default(),
            false,
        )
        .map(|(list, _)| list)
    }

    /// Capture as in [Self::snapshot_progressive], with coarse stage timings.
    ///
    /// # Errors
    /// Same as [Self::snapshot_progressive].
    pub fn snapshot_progressive_profiled(
        &self,
        options: &SearchOptions,
        cancel: Arc<AtomicBool>,
        prefix: usize,
        ready: impl FnOnce(Vec<SnapshotRow>) -> Result<()>,
    ) -> Result<(ListSnapshot, SnapshotTiming)> {
        self.snapshot_build(
            options,
            cancel,
            prefix,
            ready,
            SnapshotBudget::default(),
            true,
        )
    }

    fn snapshot_build(
        &self,
        options: &SearchOptions,
        cancel: Arc<AtomicBool>,
        prefix: usize,
        ready: impl FnOnce(Vec<SnapshotRow>) -> Result<()>,
        budget: SnapshotBudget,
        profile: bool,
    ) -> Result<(ListSnapshot, SnapshotTiming)> {
        if prefix > MAX_PAGE {
            return Err(Error::Invalid("Browse prefix is too large"));
        }
        let started = Instant::now();
        let deadline = started
            .checked_add(budget.duration)
            .ok_or(Error::Invalid("Invalid browse time budget"))?;
        scan_active(&cancel, Some(deadline))?;
        let mut options = options.clone();
        options.before = None;
        options.limit = None;
        options.full = false;
        let mut scratch = open_scratch()
            .map_err(Error::from)
            .map_err(snapshot_error)?;
        scratch
            .execute_batch("PRAGMA page_size=4096;")
            .map_err(Error::from)
            .map_err(snapshot_error)?;
        scratch
            .pragma_update(None, "max_page_count", budget.pages)
            .map_err(Error::from)
            .map_err(snapshot_error)?;
        scratch
            .execute_batch(SCHEMA)
            .map_err(Error::from)
            .map_err(snapshot_error)?;
        let stop = cancel.clone();
        scratch.progress_handler(
            4096,
            Some(move || stop.load(Ordering::Relaxed) || Instant::now() >= deadline),
        )?;

        let mut timing = SnapshotTiming::default();
        let prepared = Cell::new(Duration::ZERO);
        let mut notify = (prefix > 0).then_some(ready);
        let mut indices = Vec::<Slot>::with_capacity(prefix);
        let built = (|| -> Result<usize> {
            let tx = rusqlite::Transaction::new_unchecked(
                &scratch,
                rusqlite::TransactionBehavior::Deferred,
            )?;
            let total = {
                let mut insert = tx.prepare(&insert_sql(INSERT_CHUNK))?;
                let mut rowid = 0_i64;
                let mut packet = Vec::with_capacity(INSERT_CHUNK * SLOT_COLUMNS);
                // Hold one main read transaction while streaming. Even a
                // short/empty prefix and its metadata use the same read time.
                let source = self
                    .db
                    .is_autocommit()
                    .then(|| {
                        rusqlite::Transaction::new_unchecked(
                            &self.db,
                            rusqlite::TransactionBehavior::Deferred,
                        )
                    })
                    .transpose()?;
                let total = self.with_scan(cancel.clone(), Some(deadline), |flag, end| {
                    let mut emit = |indices: &[Slot], t: &mut SnapshotTiming| {
                        if let Some(callback) = notify.take() {
                            scan_active(flag, end)?;
                            let started_hydrate = Instant::now();
                            let rows = self.hydrate_indices(indices, flag)?;
                            if rows.iter().any(|r| r.removed) {
                                return Err(Error::Invalid("Missing captured browse row"));
                            }
                            if profile {
                                t.hydrate_prefix = started_hydrate.elapsed();
                                t.prefix_ready = Some(started.elapsed());
                            }
                            callback(rows)?;
                        }
                        Ok(())
                    };
                    let found = self.scan_tuned(
                        &options,
                        Projection::Hints,
                        flag,
                        end,
                        ScanTuning {
                            prefix,
                            prepared: || {
                                if profile {
                                    prepared.set(started.elapsed());
                                }
                            },
                        },
                        |id, delivery, cutoff, fields, _| {
                            if profile && rowid == 0 {
                                timing.first_match = Some(started.elapsed());
                            }
                            let flags = pack(fields);
                            if indices.len() < prefix {
                                indices.push((read_ordinal(rowid)?, id, delivery, flags));
                                if indices.len() == prefix {
                                    emit(&indices, &mut timing)?;
                                }
                            }
                            rowid += 1;
                            packet.extend_from_slice(&[rowid, id, delivery, cutoff, flags]);
                            if packet.len() == INSERT_CHUNK * SLOT_COLUMNS {
                                let writing = profile.then(Instant::now);
                                insert.execute(params_from_iter(&packet))?;
                                if let Some(writing) = writing {
                                    timing.scratch_write += writing.elapsed();
                                }
                                packet.clear();
                            }
                            Ok(())
                        },
                    )?;
                    if profile {
                        timing.scan = started.elapsed();
                    }
                    emit(&indices, &mut timing)?;
                    Ok(found)
                })?;
                drop(source);
                if !packet.is_empty() {
                    let writing = profile.then(Instant::now);
                    tx.prepare(&insert_sql(packet.len() / SLOT_COLUMNS))?
                        .execute(params_from_iter(&packet))?;
                    if let Some(writing) = writing {
                        timing.scratch_write += writing.elapsed();
                    }
                }
                total
            };
            scan_active(&cancel, Some(deadline))?;
            let writing = profile.then(Instant::now);
            tx.commit()?;
            if let Some(writing) = writing {
                timing.scratch_write += writing.elapsed();
            }
            Ok(total)
        })();
        scratch.progress_handler(0, None::<fn() -> bool>)?;
        scan_active(&cancel, Some(deadline))?;
        timing.prepare = prepared.get();
        timing.total = started.elapsed();
        Ok((
            ListSnapshot {
                db: scratch,
                total: built.map_err(snapshot_error)?,
            },
            timing,
        ))
    }

    /// Rehydrate metadata for an already ordered prefix without changing slots.
    /// Preserves captured delivery and match hints where that delivery survives.
    ///
    /// # Errors
    /// A prefix larger than 1,024, cancellation or a read error.
    pub fn refresh_snapshot_rows(
        &self,
        rows: &[SnapshotRow],
        cancel: &AtomicBool,
    ) -> Result<Vec<SnapshotRow>> {
        if rows.len() > MAX_PAGE {
            return Err(Error::Invalid("Browse prefix is too large"));
        }
        let indices = rows
            .iter()
            .map(|row| {
                (
                    row.index,
                    row.article.id,
                    row.article.entry.id,
                    pack(
                        &row.article
                            .matched
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>(),
                    ),
                )
            })
            .collect::<Vec<_>>();
        self.hydrate_indices(&indices, cancel)
    }
}

impl ListSnapshot {
    /// Number of frozen slots, including items deleted after capture.
    pub fn total(&self) -> usize {
        self.total
    }

    /// Find a logical article's zero-based ordinal via the unique ID index.
    ///
    /// # Errors
    /// Returns a temporary database read error.
    pub fn position(&self, id: i64) -> Result<Option<usize>> {
        use rusqlite::OptionalExtension;
        self.db
            .prepare_cached("SELECT position-1 FROM slots WHERE article_id=?")?
            .query_row([id], |r| r.get::<_, i64>(0))
            .optional()?
            .map(read_ordinal)
            .transpose()
    }

    /// Lookup the frozen cutoff of this logical article. Use this instead of
    /// a current row's date when applying relative bulk actions.
    ///
    /// # Errors
    /// Returns a temporary database read error.
    pub fn cutoff(&self, id: i64) -> Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .db
            .prepare_cached("SELECT cutoff_ms FROM slots WHERE article_id=?")?
            .query_row([id], |row| row.get(0))
            .optional()?)
    }

    /// Iterate a bounded ordinal interval in order, streaming only keys and
    /// the frozen date used for range actions. No profile database access.
    ///
    /// # Errors
    /// Returns callback, cancellation, and temporary database read errors.
    pub fn visit_keys(
        &self,
        range: Range<usize>,
        cancel: &AtomicBool,
        mut visit: impl FnMut(usize, i64, i64) -> Result<()>,
    ) -> Result<()> {
        ensure_active(cancel)?;
        let mut stmt = self.db.prepare_cached(
            "SELECT position-1,article_id,cutoff_ms FROM slots WHERE position>? AND position<=? ORDER BY position",
        )?;
        let mut rows = stmt.query([ordinal(range.start), ordinal(range.end.min(self.total))])?;
        while let Some(r) = rows.next()? {
            ensure_active(cancel)?;
            visit(read_ordinal(r.get(0)?)?, r.get(1)?, r.get(2)?)?;
        }
        Ok(())
    }

    /// Stream logical IDs with their zero-based ordinal, without fetching rows.
    ///
    /// # Errors
    /// Returns callback, cancellation, and temporary database read errors.
    pub fn visit_ids(
        &self,
        range: Range<usize>,
        cancel: &AtomicBool,
        visit: impl FnMut(usize, i64) -> Result<()>,
    ) -> Result<()> {
        self.visit_filtered_ids(range, None, cancel, visit)
    }

    /// Stream only matching logical IDs from a frozen ordinal range. An optional
    /// reference ID and cutoff excludes the reference and equal/newer dates.
    /// The caller should obtain the cutoff using [Self::cutoff], not live fields.
    ///
    /// # Errors
    /// Returns callback, cancellation, and temporary database read errors.
    pub fn visit_filtered_ids(
        &self,
        range: Range<usize>,
        older: Option<(i64, i64)>,
        cancel: &AtomicBool,
        mut visit: impl FnMut(usize, i64) -> Result<()>,
    ) -> Result<()> {
        ensure_active(cancel)?;
        let from = ordinal(range.start);
        let to = ordinal(range.end.min(self.total));
        let mut stmt = self.db.prepare_cached(if older.is_some() {
            "SELECT position-1,article_id FROM slots
             WHERE position>? AND position<=? AND cutoff_ms<? AND article_id<>? ORDER BY position"
        } else {
            "SELECT position-1,article_id FROM slots
             WHERE position>? AND position<=? ORDER BY position"
        })?;
        let mut rows = if let Some((id, cutoff)) = older {
            stmt.query([from, to, cutoff, id])?
        } else {
            stmt.query([from, to])?
        };
        while let Some(r) = rows.next()? {
            ensure_active(cancel)?;
            visit(read_ordinal(r.get(0)?)?, r.get(1)?)?;
        }
        ensure_active(cancel)
    }

    /// Materialize compact IDs in ordinal order for a bulk command.
    ///
    /// # Errors
    /// Returns cancellation and read errors.
    pub fn ids(&self, range: Range<usize>, cancel: &AtomicBool) -> Result<Vec<i64>> {
        let mut ids = Vec::new();
        self.visit_ids(range, cancel, |_, id| {
            ids.push(id);
            Ok(())
        })?;
        Ok(ids)
    }

    /// Read one page at an indexed ordinal in the frozen membership/order.
    /// A disappeared delivery falls back to the live representative of its
    /// original article, but the article may not move or join another slot.
    ///
    /// # Errors
    /// Rejects pages larger than 1,024. Returns cancellation and read errors.
    pub fn page(
        &self,
        store: &Store,
        offset: usize,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<Vec<SnapshotRow>> {
        ensure_active(cancel)?;
        if limit > MAX_PAGE {
            return Err(Error::Invalid("Browse page is too large"));
        }
        let mut indices = Vec::new();
        let mut stmt = self.db.prepare_cached(
            "SELECT position-1,article_id,delivery_id,flags FROM slots WHERE position>? ORDER BY position LIMIT ?",
        )?;
        let mut rows = stmt.query([ordinal(offset), ordinal(limit)])?;
        while let Some(r) = rows.next()? {
            indices.push((
                read_ordinal(r.get(0)?)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ));
        }
        drop(rows);
        store.hydrate_indices(&indices, cancel)
    }
}

impl Store {
    fn hydrate_indices(&self, indices: &[Slot], cancel: &AtomicBool) -> Result<Vec<SnapshotRow>> {
        ensure_active(cancel)?;
        let mut out = Vec::with_capacity(indices.len());
        let mut items = self.db.prepare_cached(&format!(
            "SELECT {ENTRY},'','','[]',{STATE},{TAGS},{SOURCES} FROM json_each(?1) request
            CROSS JOIN articles a ON a.id=json_extract(request.value,'$[1]')
            JOIN article_states s ON s.article_id=a.id
            JOIN feed_entries e ON e.id=coalesce((SELECT old.id FROM feed_entries old
                WHERE old.id=json_extract(request.value,'$[2]') AND old.article_id=a.id),a.representative)
            ORDER BY request.key"
        ))?;
        for chunk in indices.chunks(PAGE_CHUNK) {
            ensure_active(cancel)?;
            let mut live = items
                .query_map([serde_json::to_string(chunk)?], article)?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .peekable();
            for &(index, id, delivery, flags) in chunk {
                let mut article = Article {
                    id,
                    ..Article::default()
                };
                let removed = live.peek().is_none_or(|next| next.id != id);
                if !removed && let Some(mut next) = live.next() {
                    if next.entry.id == delivery {
                        next.matched = unpack(flags);
                    }
                    article = next;
                }
                out.push(SnapshotRow {
                    index,
                    article,
                    removed,
                });
            }
        }
        ensure_active(cancel)?;
        Ok(out)
    }
}
