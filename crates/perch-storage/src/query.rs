mod snapshot;
pub use snapshot::{ListSnapshot, SnapshotRow, SnapshotTiming};

use crate::Scalar;
use crate::{Article, Entry, Error, Result, SearchOptions, Store};
use perch_core::{Document, Query, normalize};
use rusqlite::{
    Connection, Row, params, params_from_iter,
    types::{Type, Value},
};
use std::{
    collections::HashSet,
    fmt::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Projection {
    Article,
    Keys,
    Count,
    Hints,
}

/// Scoped cancellation/deadline hook; a reader does not keep cancellation state
/// or retain a WAL snapshot after its statement is dropped.
struct ScanGuard<'a>(&'a Store);

struct ScanTuning<F> {
    prefix: usize,
    prepared: F,
}

fn scan_active(cancel: &AtomicBool, deadline: Option<Instant>) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else if deadline.is_some_and(|end| Instant::now() >= end) {
        Err(Error::SnapshotTimeout)
    } else {
        Ok(())
    }
}

impl Drop for ScanGuard<'_> {
    fn drop(&mut self) {
        let store = self.0;
        if let Ok(mut signal) = store.signal.lock() {
            *signal = None;
        }
    }
}

fn state_only(expression: &str) -> bool {
    // This is only a fast path, not a parser. Exclude archive scopes because
    // they can match a non-representative delivery.
    !expression.trim().is_empty()
        && expression.split_whitespace().all(|word| {
            matches!(
                word,
                "is:read"
                    | "is:unread"
                    | "is:starred"
                    | "is:read_later"
                    | "is:read-later"
                    | "is:later"
                    | "is:hidden"
                    | "is:updated"
                    | "is:unconfirmed"
                    | "AND"
            )
        })
}

pub(crate) fn json<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    idx: usize,
) -> rusqlite::Result<T> {
    serde_json::from_str(row.get_ref(idx)?.as_str()?)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(e)))
}

// Zero is reserved as the high character of a unigram. Offset scalar values
// by one, and encode in 21 bits each (0x110000 < 2^21).
fn key(a: u64, b: u64) -> u64 {
    (a << 21) | b
}
fn point(c: char) -> u64 {
    u64::from(c as u32) + 1
}
fn short(text: &str) -> String {
    let mut prev = 0;
    let mut grams = HashSet::new();
    let mut result = String::new();
    for c in text.chars().map(point) {
        for id in [c, key(prev, c)] {
            if grams.insert(id) {
                let _ = write!(&mut result, "{id:x} ");
            }
        }
        prev = c;
    }
    result
}

pub(crate) fn index(
    db: &Connection,
    id: i64,
    title: &str,
    summary: &str,
    body: &str,
    existing: bool,
) -> Result<()> {
    if existing {
        db.prepare_cached("DELETE FROM article_search WHERE rowid=?")?
            .execute([id])?;
        db.prepare_cached("DELETE FROM short_search WHERE rowid=?")?
            .execute([id])?;
    }
    let mut folded = normalize(title);
    for part in [summary, body] {
        folded.push('\n');
        folded.push_str(&normalize(part));
    }
    // FTS5's trigram tokenizer treats NUL as a separator in some SQLite builds.
    if folded.contains('\0') {
        folded = folded.replace('\0', " ");
    }
    db.prepare_cached("INSERT INTO article_search(rowid,grams) VALUES(?,?)")?
        .execute(params![id, folded])?;
    db.prepare_cached("INSERT INTO short_search(rowid,grams) VALUES(?,?)")?
        .execute(params![id, short(&folded)])?;
    Ok(())
}

pub(crate) fn reindex(db: &Connection) -> Result<()> {
    db.execute_batch(
        "INSERT INTO article_search(article_search) VALUES('delete-all');
        INSERT INTO short_search(short_search) VALUES('delete-all');",
    )?;
    let mut stmt=db.prepare("SELECT e.id,e.title,coalesce(c.summary,''),coalesce(c.body,'') FROM feed_entries e LEFT JOIN entry_contents c ON c.entry_id=e.id")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        index(
            db,
            row.get(0)?,
            &row.get::<_, String>(1)?,
            &row.get::<_, String>(2)?,
            &row.get::<_, String>(3)?,
            false,
        )?;
    }
    Ok(())
}

// Collect only positive, mandatory grams. Bound expression size; the entire
// AST, not the candidate set, always determines membership.
fn candidates(expr: &Query) -> (String, String) {
    let mut tri = Vec::new();
    let mut small = Vec::new();
    for s in expr.required_literals().into_iter().take(32) {
        if s.contains('\0') {
            continue;
        }
        let mut points = s.chars();
        let Some(a) = points.next() else {
            continue;
        };
        let Some(b) = points.next() else {
            small.push(format!("{:x}", point(a)));
            continue;
        };
        let mut chars = vec![a, b];
        chars.extend(points.take(64));
        if chars.len() == 2 {
            small.push(format!("{:x}", key(point(a), point(b))));
        } else {
            for g in chars.windows(3).take(64 - tri.len()) {
                let part = g.iter().collect::<String>().replace('"', "\"\"");
                tri.push(format!("\"{part}\""));
            }
        }
    }
    (tri.join(" AND "), small.join(" AND "))
}

const ENTRY: &str = "e.id,e.feed_id,e.external_id,e.title,e.url,e.author,e.published";
const CONTENT: &str = "coalesce(c.summary,''),coalesce(c.body,''),coalesce(c.attachments,'[]')";
const STATE: &str = "a.id,s.read_at,s.starred,s.read_later,s.hidden,s.acknowledged<a.revision,a.revision,a.fetched,a.updated,s.score,s.read_epoch";
const TAGS: &str = "(SELECT json_group_array(name) FROM article_tags t WHERE t.article_id=a.id AND coalesce(t.manual,t.automatic)=1)";
const SOURCES: &str =
    "(SELECT json_group_array(DISTINCT feed_id) FROM feed_entries e2 WHERE e2.article_id=a.id)";

fn entry(r: &Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: r.get(0)?,
        feed_id: r.get(1)?,
        external_id: r.get(2)?,
        title: r.get(3)?,
        url: r.get(4)?,
        author: r.get(5)?,
        published: r.get(6)?,
        summary: r.get(7)?,
        body: r.get(8)?,
        attachments: json(r, 9)?,
    })
}
fn article(r: &Row<'_>) -> rusqlite::Result<Article> {
    Ok(Article {
        id: r.get(10)?,
        entry: entry(r)?,
        read_at: r.get(11)?,
        starred: r.get(12)?,
        read_later: r.get(13)?,
        hidden: r.get(14)?,
        unconfirmed: r.get(15)?,
        revision: r.get(16)?,
        fetched: r.get(17)?,
        updated: r.get(18)?,
        score: r.get(19)?,
        read_epoch: r.get(20)?,
        tags: json(r, 21)?,
        sources: json(r, 22)?,
        matched: vec![],
    })
}

#[derive(Clone)]
struct SourceFields {
    feed: String,
    folder: String,
    tags: Vec<String>,
    archived: bool,
}

fn source_fields(r: &Row<'_>, base: usize) -> rusqlite::Result<SourceFields> {
    Ok(SourceFields {
        feed: r.get(base)?,
        folder: r.get(base + 1)?,
        tags: json(r, base + 2)?,
        archived: r.get(base + 3)?,
    })
}

fn document(r: &Row<'_>) -> rusqlite::Result<Document> {
    document_with_source(r, source_fields(r, 23)?)
}

fn document_with_source(r: &Row<'_>, source: SourceFields) -> rusqlite::Result<Document> {
    let e = entry(r)?;
    let has_image = e.attachments.iter().any(|a| a.mime.starts_with("image/"))
        || e.body.contains("<img")
        || e.summary.contains("<img");
    let has_link = !e.url.is_empty() || e.body.contains("href=") || e.summary.contains("href=");
    Ok(Document {
        title: e.title,
        body: e.body,
        summary: e.summary,
        author: e.author,
        url: e.url,
        feed: source.feed,
        folder: source.folder,
        tags: json(r, 21)?,
        feed_tags: source.tags,
        read_at: r.get(11)?,
        published: e.published,
        fetched: r.get(17)?,
        updated: r.get(18)?,
        starred: r.get(12)?,
        read_later: r.get(13)?,
        hidden: r.get(14)?,
        archived: source.archived,
        unconfirmed: r.get(15)?,
        has_image,
        has_link,
        has_attachment: !e.attachments.is_empty(),
        score: r.get(19)?,
    })
}
const FEED_FIELDS: &str = "f.title,coalesce(p.path,''),f.tags,f.archived";
const JOIN: &str = "JOIN feed_entries e ON e.article_id=a.id JOIN feeds f ON f.id=e.feed_id
    LEFT JOIN entry_contents c ON c.entry_id=e.id LEFT JOIN folder_paths p ON p.id=f.folder_id";

impl Store {
    /// Recreate all search postings atomically.
    ///
    /// # Errors
    /// Returns an error on insufficient space or database failure.
    pub fn rebuild_search(&self) -> Result<()> {
        let tx = self.write()?;
        reindex(&tx)?;
        crate::order_keys::fill(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Get all deliveries, representative first.
    ///
    /// # Errors
    /// Returns database or stored data errors.
    pub fn entries(&self, article_id: i64) -> Result<Vec<Entry>> {
        Ok(self
            .db
            .prepare_cached(&format!(
                "SELECT {ENTRY},{CONTENT} FROM feed_entries e
            LEFT JOIN entry_contents c ON c.entry_id=e.id JOIN articles a ON a.id=e.article_id
            WHERE a.id=? ORDER BY (e.id=a.representative) DESC,e.id"
            ))?
            .query_map([article_id], entry)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Retrieve one article, including the full representative entry.
    ///
    /// # Errors
    /// Returns an error if the article is missing.
    pub fn article(&self, id: i64) -> Result<Article> {
        Ok(self
            .db
            .prepare_cached(&format!(
                "SELECT {ENTRY},{CONTENT},{STATE},{TAGS},{SOURCES} FROM articles a
            JOIN article_states s ON s.article_id=a.id JOIN feed_entries e ON e.id=a.representative
            LEFT JOIN entry_contents c ON c.entry_id=e.id WHERE a.id=?"
            ))?
            .query_row([id], article)?)
    }

    /// Build one independent rule/search input per source; rule inputs omit prior automatic tags, hidden and score.
    ///
    /// # Errors
    /// Fails if the stored data cannot be read.
    pub fn documents(&self, id: i64, for_rules: bool) -> Result<Vec<Document>> {
        let mut sql=format!("SELECT {ENTRY},{CONTENT},{STATE},{TAGS},NULL,{FEED_FIELDS}
            FROM articles a JOIN article_states s ON s.article_id=a.id {JOIN} WHERE a.id=? ORDER BY e.id");
        if for_rules {
            sql = sql
                .replace("coalesce(t.manual,t.automatic)", "t.manual")
                .replace("s.hidden,", "coalesce(s.manual_hide,0),")
                .replace(
                    ",s.score,",
                    ",coalesce(json_extract(f.settings,'$.score'),0),",
                );
        }
        Ok(self
            .db
            .prepare_cached(&sql)?
            .query_map([id], document)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Count unread, visible articles with a live subscription, deduplicating sources.
    ///
    /// # Errors
    /// Returns database errors.
    pub fn unread(&self) -> Result<i64> {
        Ok(self.db.scalar("SELECT CASE WHEN EXISTS(SELECT 1 FROM feeds WHERE archived=1)
            THEN (SELECT count(*) FROM article_states s WHERE s.read_at IS NULL AND s.hidden=0 AND EXISTS(
            SELECT 1 FROM feed_entries e JOIN feeds f ON f.id=e.feed_id WHERE e.article_id=s.article_id AND f.archived=0))
            ELSE (SELECT count(*) FROM article_states WHERE read_at IS NULL AND hidden=0) END",[])?)
    }

    /// Query a stable read snapshot. By default use descending acquisition time and ID.
    /// For other orders, the last ID in `before` resolves the representative sort key.
    /// Rebuild the view when sort fields have changed between page requests.
    ///
    /// # Errors
    /// Returns a positioned search error for bad expressions, or database errors.
    pub fn list(&self, o: &SearchOptions) -> Result<Vec<Article>> {
        self.list_with_cancel(o, Arc::new(AtomicBool::new(false)))
    }

    /// Search with a caller-owned cancellation signal. Cancels the SQLite VM too.
    ///
    /// # Errors
    /// Returns [Error::Cancelled] or the same errors as [Self::list].
    pub fn list_with_cancel(
        &self,
        o: &SearchOptions,
        cancel: Arc<AtomicBool>,
    ) -> Result<Vec<Article>> {
        self.collect_list(o, cancel, None)
    }

    /// List at most the caller's exact result and dynamic metadata budgets in one read.
    /// Large individual values and extra matched rows are refused before taking
    /// ownership of their storage; a smaller caller-provided limit applies normally.
    ///
    /// # Errors
    /// Returns [Error::ListBudgetExceeded] instead of any partial listing, or any
    /// error from [Self::list].
    pub fn list_bounded(
        &self,
        o: &SearchOptions,
        max_rows: usize,
        max_bytes: usize,
    ) -> Result<Vec<Article>> {
        self.collect_list(
            o,
            Arc::new(AtomicBool::new(false)),
            Some((max_rows, max_bytes)),
        )
    }

    fn collect_list(
        &self,
        o: &SearchOptions,
        cancel: Arc<AtomicBool>,
        budget: Option<(usize, usize)>,
    ) -> Result<Vec<Article>> {
        let mut items = Vec::new();
        let mut bytes = 0usize;
        self.with_scan(cancel, None, |cancel, end| {
            self.scan(o, Projection::Article, cancel, end, |_, _, _, _, row| {
                let row = row.ok_or(Error::Invalid("Missing article projection"))?;
                if let Some((max_rows, max_bytes)) = budget {
                    if items.len() == max_rows {
                        return Err(Error::ListBudgetExceeded);
                    }
                    let entry = &row.entry;
                    bytes = [
                        entry.title.as_str(),
                        &entry.url,
                        &entry.summary,
                        &entry.body,
                        &entry.author,
                    ]
                    .into_iter()
                    .chain(entry.external_id.as_deref())
                    .chain(row.tags.iter().map(String::as_str))
                    .chain(row.matched.iter().map(String::as_str))
                    .chain(
                        entry
                            .attachments
                            .iter()
                            .flat_map(|a| [a.url.as_str(), a.mime.as_str()]),
                    )
                    .fold(bytes, |n, text| {
                        n.saturating_add(text.len()).saturating_add(24)
                    })
                    .saturating_add(row.sources.len().saturating_mul(32));
                    if bytes > max_bytes {
                        return Err(Error::ListBudgetExceeded);
                    }
                }
                items.push(row);
                Ok(())
            })
        })?;
        Ok(items)
    }

    /// Count unique matching articles without hydrating list rows. Honors limit
    /// and cursor just as [Self::list] does.
    ///
    /// # Errors
    /// Returns parse and database errors.
    pub fn query_count(&self, o: &SearchOptions) -> Result<usize> {
        self.query_count_with_cancel(o, Arc::default())
    }

    /// Count as in [Self::query_count], with an external cancellation signal.
    ///
    /// # Errors
    /// Reports malformed expressions, SQLite failures or [Error::Cancelled].
    pub fn query_count_with_cancel(
        &self,
        o: &SearchOptions,
        cancel: Arc<AtomicBool>,
    ) -> Result<usize> {
        self.with_scan(cancel, None, |cancel, end| {
            self.scan(o, Projection::Count, cancel, end, |_, _, _, _, _| Ok(()))
        })
    }

    /// Return only logical IDs in display order with no article row allocation.
    ///
    /// # Errors
    /// Returns parse, cancellation or database errors.
    pub fn query_ids(&self, o: &SearchOptions, cancel: Arc<AtomicBool>) -> Result<Vec<i64>> {
        let mut ids = Vec::new();
        self.with_scan(cancel, None, |cancel, end| {
            self.scan(o, Projection::Keys, cancel, end, |id, _, _, _, _| {
                ids.push(id);
                Ok(())
            })
        })?;
        Ok(ids)
    }

    fn with_scan<T>(
        &self,
        cancel: Arc<AtomicBool>,
        end: Option<Instant>,
        scan: impl FnOnce(&AtomicBool, Option<Instant>) -> Result<T>,
    ) -> Result<T> {
        scan_active(&cancel, end)?;
        let _guard = ScanGuard(self);
        *self.signal.lock().map_err(|_| Error::Cancelled)? = Some((cancel.clone(), end));
        let result = scan(&cancel, end);
        scan_active(&cancel, end)?;
        result
    }

    fn scan(
        &self,
        o: &SearchOptions,
        projection: Projection,
        cancel: &AtomicBool,
        end: Option<Instant>,
        visit: impl FnMut(i64, i64, i64, &[&'static str], Option<Article>) -> Result<()>,
    ) -> Result<usize> {
        self.scan_tuned(
            o,
            projection,
            cancel,
            end,
            ScanTuning {
                prefix: 0,
                prepared: || {},
            },
            visit,
        )
    }

    fn scan_tuned(
        &self,
        o: &SearchOptions,
        projection: Projection,
        cancel: &AtomicBool,
        end: Option<Instant>,
        tuning: ScanTuning<impl FnOnce()>,
        mut visit: impl FnMut(i64, i64, i64, &[&'static str], Option<Article>) -> Result<()>,
    ) -> Result<usize> {
        let clock = perch_core::Clock::new(
            o.now,
            if o.timezone.is_empty() {
                "local"
            } else {
                &o.timezone
            },
        )
        .map_err(|e| Error::Search(e.to_string()))?;
        let expr = (!o.search.trim().is_empty())
            .then(|| Query::parse_with(&o.search, &o.saved))
            .transpose()
            .map_err(|e| Error::Search(e.to_string()))?;
        if o.limit == Some(0) {
            return Ok(0);
        }
        let mut count = 0;
        let exact_tag = expr.as_ref().and_then(|query| {
            let raw = o.search.trim().strip_prefix("tag:")?;
            if raw.starts_with(['"', '/'])
                || raw
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '(' | ')'))
            {
                return None;
            }
            query.required_tags().into_iter().next()
        });
        let exact_folder = expr.as_ref().and_then(Query::exact_folder);
        let verify = expr
            .as_ref()
            .filter(|_| !state_only(&o.search) && exact_tag.is_none() && exact_folder.is_none());
        // For a dense tag and a short first page, walking the timeline and
        // checking (article,name) beats sorting all matched IDs. Probe only a
        // bounded prefix. Sparse tags retain the inverse by-tag index.
        let dense_tag = if let Some(tag) = exact_tag
            && let Some(limit) = o
                .limit
                .or((tuning.prefix > 0).then_some(tuning.prefix))
                .filter(|n| *n <= 100)
            && matches!(o.sort.as_str(), "" | "fetched")
            && o.before.is_none()
            && o.feed_id.is_none()
            && o.folder.is_none()
            && !o.unread
            && !o.starred
            && !o.read_later
            && !o.hidden
            && !o.archived
            && !o.unconfirmed
            && projection != Projection::Count
        {
            let dir = if o.ascending { "ASC" } else { "DESC" };
            let hits: i64 = self.db.scalar(&format!(
                "SELECT count(*) FROM
                (SELECT id FROM articles INDEXED BY timeline ORDER BY fetched {dir}, id {dir} LIMIT 512) sample
                JOIN article_tags t ON t.article_id=sample.id AND t.name=? AND coalesce(t.manual,t.automatic)=1
                JOIN article_states s ON s.article_id=sample.id AND s.hidden=0"
            ), [tag])?;
            hits >= ((limit as i64) * 2)
        } else {
            false
        };
        // A very dense exact title literal is more responsive as a streaming
        // scan than as a near-full FTS result sorted before its first row.
        // The normalized representative-key probe estimates cost only. Every
        // delivery and the complete original predicate are still verified.
        let typed = o.search.trim();
        let title_query = typed
            .strip_prefix("search:")
            .and_then(|name| o.saved.get(name))
            .map_or(typed, |saved| saved.trim());
        let dense_title = if tuning.prefix > 0
            && o.feed_id.is_none()
            && o.folder.is_none()
            && !o.unread
            && !o.starred
            && !o.read_later
            && !o.hidden
            && !o.archived
            && !o.unconfirmed
            && matches!(o.sort.as_str(), "" | "fetched")
            && let Some(q) = verify
            && title_query.strip_prefix("title:").is_some_and(|value| {
                !value.is_empty()
                    && !value
                        .chars()
                        .any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | '/' | '(' | ')'))
            })
            && let [("title", literal)] = q.required_text_fields().as_slice()
        {
            let dir = if o.ascending { "ASC" } else { "DESC" };
            let hits:i64=self.db.scalar(&format!(
                "SELECT count(*) FROM
                 (SELECT title_key FROM articles INDEXED BY timeline ORDER BY fetched {dir},id {dir} LIMIT 512)
                 WHERE instr(title_key,?)>0"
            ),[literal])?;
            hits >= i64::try_from(tuning.prefix.clamp(16, 100) * 2).unwrap_or(200)
        } else {
            false
        };
        let mut filters = Vec::new();
        let mut args = Vec::<Value>::new();
        let mut join = String::new();
        if let Some(expr) = &expr {
            let (tri, small) = if dense_title {
                (String::new(), String::new())
            } else {
                candidates(expr)
            };
            for (table, terms) in [("article_search", tri), ("short_search", small)] {
                if !terms.is_empty() {
                    let _ = write!(&mut join, " JOIN {table} ON {table}.rowid=e.id");
                    filters.push(format!("{table} MATCH ?"));
                    args.push(terms.into());
                }
            }
            for flag in expr.required_flags() {
                let predicate = match flag {
                    "is:read" => "s.read_at IS NOT NULL",
                    "is:unread" => "s.read_at IS NULL",
                    "is:starred" => "s.starred=1",
                    "is:read_later" => "s.read_later=1",
                    "is:hidden" => "s.hidden=1",
                    "is:archived" => "f.archived=1",
                    "is:updated" => "s.acknowledged<a.revision",
                    _ => continue,
                };
                filters.push(predicate.to_string());
            }
            for name in expr.required_tags().into_iter().take(8) {
                filters.push(if dense_tag {
                    "EXISTS (SELECT 1 FROM article_tags WHERE article_id=a.id AND name=? AND coalesce(manual,automatic)=1)"
                } else {
                    "a.id IN (SELECT article_id FROM article_tags WHERE name=? AND coalesce(manual,automatic)=1)"
                }.into());
                args.push(name.to_owned().into());
            }
        }
        if let Some(id) = o.feed_id {
            filters.push("e.feed_id=?".into());
            args.push(id.into());
        }
        if let Some(path) = &o.folder {
            filters.push("(coalesce(p.path,'')=? OR instr(p.path,?||'/')=1)".into());
            args.push(path.clone().into());
            args.push(path.clone().into());
        }
        // The folder expression and any AND siblings refer to one delivery,
        // not merely the primary article's preferred source.
        let folder_hints = expr.as_ref().map_or_else(Vec::new, Query::required_folders);
        for path in folder_hints.iter().take(8) {
            filters.push("(perch_sort(coalesce(p.path,''))=? OR instr(perch_sort(coalesce(p.path,'')),?||'/')=1)".into());
            args.push((*path).to_owned().into());
            args.push((*path).to_owned().into());
        }
        // Order expressions are internal constants, never user-provided SQL.
        let delivery = " JOIN feed_entries rep ON rep.id=a.representative";
        let (sort, sort_join) = match o.sort.as_str() {
            "" | "fetched" => ("a.fetched", ""),
            "updated" => ("a.updated", ""),
            "score" => ("s.score", ""),
            "published" => ("coalesce(rep.published,a.fetched)", delivery),
            "title" => ("a.title_key", ""),
            "feed" => ("a.feed_key", ""),
            _ => return Err(Error::Invalid("Unknown sort order")),
        };
        let (direction, op) = if o.ascending {
            ("ASC", ">")
        } else {
            ("DESC", "<")
        };
        if let Some((time, id)) = o.before {
            if sort == "a.fetched" {
                filters.push(format!("(a.fetched,a.id){op}(?,?)"));
                args.push(time.into());
                args.push(id.into());
            } else {
                // Use exactly the same tuple as ORDER BY, including fallback dates.
                let cursor_sort = if o.sort == "published" {
                    "coalesce(rep.published,a.fetched),a.fetched"
                } else {
                    sort
                };
                filters.push(format!("({cursor_sort},a.id){op}(SELECT {cursor_sort},a.id FROM articles a JOIN article_states s ON s.article_id=a.id {sort_join} WHERE a.id=?)"));
                args.push(id.into());
            }
        }
        let multi = verify.is_some()
            || o.feed_id.is_some()
            || o.folder.is_some()
            || o.archived
            || !folder_hints.is_empty();
        let compact = !multi && projection == Projection::Hints;
        if o.hidden {
            filters.push("s.hidden=1".into());
        } else if !expr.as_ref().is_some_and(Query::includes_hidden) {
            filters.push("s.hidden=0".into());
        }
        if o.archived {
            filters.push("f.archived=1".into());
        } else if !(o.starred
            || o.read_later
            || expr.as_ref().is_some_and(Query::includes_archived))
        {
            // If all subscriptions are live, invariants guarantee a live
            // representative. SQLite evaluates the uncorrelated branch once.
            // With any archived feed, check the chosen delivery in this same
            // statement's snapshot (no race with a concurrent archive).
            filters.push(if compact {
                "(NOT EXISTS (SELECT 1 FROM feeds WHERE archived=1) OR EXISTS (
                    SELECT 1 FROM feed_entries e JOIN feeds f ON f.id=e.feed_id
                    WHERE e.id=a.representative AND f.archived=0))"
                    .into()
            } else {
                "f.archived=0".into()
            });
        }
        if o.unread {
            filters.push("s.read_at IS NULL".into());
        }
        if o.starred {
            filters.push("s.starred=1".into());
        }
        if o.read_later {
            filters.push("s.read_later=1".into());
        }
        if o.unconfirmed {
            filters.push("s.acknowledged<a.revision".into());
        }
        if compact {
            filters.push("a.representative IS NOT NULL".into());
        }
        let where_clause = if filters.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", filters.join(" AND "))
        };
        let order = if multi {
            ", (e.id=a.representative) DESC,e.id"
        } else {
            ""
        };
        let entry_join = if multi {
            "e.article_id=a.id"
        } else {
            "e.id=a.representative"
        };
        let folder_first = o.feed_id.is_none()
            && (o.folder.as_ref().is_some_and(|p| !p.is_empty())
                || folder_hints.iter().any(|p| !p.is_empty()))
            && join.is_empty()
            && (projection != Projection::Count || verify.is_some());
        let paths = if (o.folder.is_some() || !folder_hints.is_empty()) && !folder_first {
            "LEFT JOIN folder_paths p ON p.id=f.folder_id"
        } else {
            ""
        };
        if projection == Projection::Count && verify.is_none() {
            let aggregate = if multi {
                "COUNT(DISTINCT a.id)"
            } else {
                "COUNT(*)"
            };
            let count = self.db.scalar::<i64, _>(
                &format!(
                    "SELECT {aggregate} FROM articles a JOIN article_states s ON s.article_id=a.id
                    JOIN feed_entries e ON {entry_join} JOIN feeds f ON f.id=e.feed_id
                    {sort_join} {paths} {join} {where_clause}"
                ),
                params_from_iter(args),
            )?;
            return Ok(usize::try_from(count)
                .unwrap_or(usize::MAX)
                .min(o.limit.unwrap_or(usize::MAX)));
        }
        // Sort IDs only: never copy full article bodies into a temporary sorter.
        // For a paged built-in view, walk the covering timeline index instead of
        // scanning the entire sparse unread-state index and sorting all matches.
        let state_page = expr.as_ref().is_some_and(|q| {
            !q.required_flags().is_empty()
                && q.required_literals().is_empty()
                && q.required_tags().is_empty()
                && o.feed_id.is_none()
                && o.folder.is_none()
                && !o.archived
        });
        let sparse = o.starred
            || o.read_later
            || o.hidden
            || o.unread
            || expr.as_ref().is_some_and(|q| {
                q.required_flags().iter().any(|flag| {
                    matches!(
                        *flag,
                        "is:unread" | "is:starred" | "is:read_later" | "is:hidden"
                    )
                })
            });
        // Stream a dense prefix from timeline without forcing a full-library
        // walk for an empty or very sparse unread view. This is a bounded
        // metadata probe, not a second page query.
        let early_state_stream = if tuning.prefix > 0
            && sort == "a.fetched"
            && !multi
            && sparse
            && join.is_empty()
            && exact_tag.is_none()
        {
            let state_filters = filters
                .iter()
                .filter(|f| f.starts_with("s.") && !f.contains("a."))
                .cloned()
                .collect::<Vec<_>>()
                .join(" AND ");
            let hits:i64=self.db.scalar(&format!(
                "SELECT count(*) FROM
                 (SELECT id FROM articles INDEXED BY timeline ORDER BY fetched {direction},id {direction} LIMIT 512) sample
                 JOIN article_states s ON s.article_id=sample.id WHERE {state_filters}"
            ),[])?;
            hits >= i64::try_from(tuning.prefix.min(32)).unwrap_or(32)
        } else {
            false
        };
        // Queries with no mandatory text or tags already need to verify
        // candidate deliveries. Stream within small article-local tie groups.
        let broad_stream = tuning.prefix > 0
            && verify.is_some()
            && join.is_empty()
            && expr.as_ref().is_some_and(|q| q.required_tags().is_empty())
            && o.feed_id.is_none()
            && o.folder.is_none()
            && folder_hints.is_empty()
            && !o.archived
            && !sparse;
        let timeline = if sort == "a.fetched"
            && (!multi || state_page || broad_stream)
            && (!sparse || o.limit.is_some() || early_state_stream)
            && (exact_tag.is_none() || dense_tag)
        {
            "INDEXED BY timeline CROSS"
        } else if (!multi || broad_stream) && sort == "a.title_key" {
            "INDEXED BY order_title CROSS"
        } else if (!multi || broad_stream) && sort == "a.feed_key" {
            "INDEXED BY order_feed CROSS"
        } else {
            ""
        };
        let limit = if !multi && let Some(n) = o.limit {
            args.push(i64::try_from(n).unwrap_or(i64::MAX).into());
            "LIMIT ?"
        } else {
            ""
        };
        let follow = if timeline.is_empty() {
            "JOIN"
        } else {
            "CROSS JOIN"
        };
        let ranked = sort == "s.score" && !multi && o.limit.is_some();
        // Restrict a subscription/folder before touching article and state rows.
        // Mandatory FTS postings may still be cheaper than a broad scope.
        let feed_first = o.feed_id.is_some() && join.is_empty();
        let (source, tie, follow) = if feed_first {
            (
                "feed_entries e INDEXED BY source_articles
             CROSS JOIN articles a ON a.id=e.article_id
             CROSS JOIN article_states s ON s.article_id=a.id"
                    .to_string(),
                "a.id",
                "CROSS JOIN",
            )
        } else if folder_first {
            (
                "folder_paths p
             CROSS JOIN feeds f INDEXED BY folder_feeds ON f.folder_id=p.id
             CROSS JOIN feed_entries e INDEXED BY source_articles ON e.feed_id=f.id
             CROSS JOIN articles a ON a.id=e.article_id
             CROSS JOIN article_states s ON s.article_id=a.id"
                    .to_string(),
                "a.id",
                "CROSS JOIN",
            )
        } else if ranked {
            (
                "article_states s INDEXED BY by_score CROSS JOIN articles a ON a.id=s.article_id"
                    .to_string(),
                "s.article_id",
                "CROSS JOIN",
            )
        } else {
            (
                format!("articles a {timeline} JOIN article_states s ON s.article_id=a.id"),
                "a.id",
                follow,
            )
        };
        let cutoff = if projection == Projection::Hints {
            match o.sort.as_str() {
                "updated" => "a.updated",
                "published" => "coalesce(rep.published,a.fetched)",
                _ => "a.fetched",
            }
        } else {
            "0"
        };
        let secondary = if o.sort == "published" {
            format!("a.fetched {direction},")
        } else {
            String::new()
        };
        let (delivery, joins) = if compact {
            ("a.representative", String::new())
        } else {
            (
                "e.id",
                if feed_first {
                    format!("{follow} feeds f ON f.id=e.feed_id")
                } else if folder_first {
                    String::new()
                } else {
                    format!(
                        "{follow} feed_entries e ON {entry_join} {follow} feeds f ON f.id=e.feed_id"
                    )
                },
            )
        };
        // COALESCE across two tables prevents an index-ordered scan. For a
        // bounded unfiltered head, take at most N from each disjoint stream
        // before merging. Only the missing-date stream needs a fallback sort.
        let sql = if o.sort == "published"
            && !multi
            && o.limit.is_some()
            && args.len() == 1
            && join.is_empty()
            && !where_clause.is_empty()
        {
            let stream = |date: &str, condition: &str| {
                format!(
                    "SELECT a.id AS aid,{delivery} AS delivery,{cutoff} AS cutoff,
                 {date} AS effective,a.fetched AS fetched
                 FROM feed_entries rep INDEXED BY entry_dates
                 CROSS JOIN articles a ON a.representative=rep.id AND a.id=rep.article_id
                 CROSS JOIN article_states s ON s.article_id=a.id
                 {joins} {where_clause} AND rep.published IS {condition} NULL
                 ORDER BY effective {direction},a.fetched {direction},a.id {direction} LIMIT ?1"
                )
            };
            let dated = stream("rep.published", "NOT");
            // A sparse missing set is cheaper to sort directly. When many
            // dates are absent, walk the timeline in result order instead.
            let missing = if self.db.prepare_cached(
                "SELECT 1 FROM feed_entries INDEXED BY entry_dates WHERE published IS NULL LIMIT 1 OFFSET 511"
            )?.exists([])? {
                format!("SELECT a.id AS aid,{delivery} AS delivery,{cutoff} AS cutoff,
                    a.fetched AS effective,a.fetched AS fetched
                    FROM articles a INDEXED BY timeline
                    CROSS JOIN feed_entries rep ON a.representative=rep.id AND a.id=rep.article_id
                    CROSS JOIN article_states s ON s.article_id=a.id
                    {joins} {where_clause} AND rep.published IS NULL
                    ORDER BY a.fetched {direction},a.id {direction} LIMIT ?1")
            } else { stream("a.fetched", "") };
            format!(
                "WITH dated AS ({dated}), missing AS ({missing})
                SELECT aid,delivery,cutoff FROM
                (SELECT * FROM dated UNION ALL SELECT * FROM missing)
                ORDER BY effective {direction},fetched {direction},aid {direction} LIMIT ?1"
            )
        } else {
            format!(
                "SELECT a.id,{delivery},{cutoff} FROM {source}
            {joins} {sort_join} {paths} {join} {where_clause}
            ORDER BY {sort} {direction},{secondary}{tie} {direction}{order} {limit}"
            )
        };
        let mut stmt = self.db.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(&args))?;
        let body = if (projection == Projection::Article && o.full)
            || verify.is_some_and(Query::requires_content)
        {
            CONTENT
        } else {
            "'','','[]'"
        };
        let sources = if projection == Projection::Article {
            SOURCES
        } else {
            "NULL"
        };
        // Large progressive scans reuse the small context per encountered
        // subscription. Re-evaluating the recursive folder view for every
        // delivery would dominate regex/OR and dense title completion.
        let cached_sources =
            projection == Projection::Hints && verify.is_some() && (broad_stream || folder_first);
        let (projection_source, verification_join) = if cached_sources {
            (
                "'' ,'' ,'[]',0",
                "JOIN feed_entries e ON e.article_id=a.id
              LEFT JOIN entry_contents c ON c.entry_id=e.id",
            )
        } else {
            (FEED_FIELDS, JOIN)
        };
        let mut cache = std::collections::HashMap::<i64, SourceFields>::new();
        let mut source_lookup = cached_sources.then(||self.db.prepare_cached(&format!(
            "SELECT {FEED_FIELDS} FROM feeds f LEFT JOIN folder_paths p ON p.id=f.folder_id WHERE f.id=?"
        ))).transpose()?;
        let mut load = if verify.is_some() || projection == Projection::Article {
            Some(self.db.prepare_cached(&format!(
                "SELECT {ENTRY},{body},{STATE},{TAGS},{sources},{projection_source}
                FROM articles a JOIN article_states s ON s.article_id=a.id {verification_join} WHERE e.id=?"
            ))?)
        } else {
            None
        };
        (tuning.prepared)();
        let mut last = None;
        while let Some(r) = rows.next()? {
            scan_active(cancel, end)?;
            let id: i64 = r.get(0)?;
            if last == Some(id) {
                continue;
            }
            let delivery: i64 = r.get(1)?;
            let mut fields = if matches!(projection, Projection::Article | Projection::Hints) {
                if exact_tag.is_some() {
                    vec!["tag"]
                } else if exact_folder.is_some() {
                    vec!["folder"]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            let mut output = None;
            if let Some(load) = &mut load {
                let mut hit = load.query([delivery])?;
                let row = hit.next()?.ok_or(Error::Invalid("Missing delivery"))?;
                if let Some(q) = verify {
                    let doc = if let Some(lookup) = &mut source_lookup {
                        let source = match cache.entry(row.get(1)?) {
                            std::collections::hash_map::Entry::Occupied(item) => item.into_mut(),
                            std::collections::hash_map::Entry::Vacant(item) => {
                                let id = *item.key();
                                item.insert(lookup.query_row([id], |r| source_fields(r, 0))?)
                            }
                        };
                        document_with_source(row, source.clone())?
                    } else {
                        document(row)?
                    };
                    if !q.matches_at(&doc, &clock) {
                        continue;
                    }
                    if matches!(projection, Projection::Article | Projection::Hints) {
                        fields = q.match_fields_at(&doc, &clock);
                    }
                }
                if projection == Projection::Article {
                    let mut a = article(row)?;
                    a.matched = fields.iter().map(|s| (*s).into()).collect();
                    if !o.full {
                        a.entry.summary.clear();
                        a.entry.body.clear();
                        a.entry.attachments.clear();
                    }
                    output = Some(a);
                }
            }
            visit(id, delivery, r.get(2)?, &fields, output)?;
            last = Some(id);
            count += 1;
            if Some(count) == o.limit {
                break;
            }
        }
        Ok(count)
    }
}
impl Store {
    /// Enumerate all logical IDs, including archived or hidden rows, without loading content.
    ///
    /// # Errors
    /// Returns database read errors.
    pub fn article_ids(&self) -> Result<Vec<i64>> {
        Ok(self
            .db
            .prepare_cached("SELECT id FROM articles ORDER BY fetched DESC,id DESC")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Count unread articles in one ordered scan over delivery metadata.
    /// Each ancestor is incremented at most once per logical article.
    ///
    /// # Errors
    /// Returns database or folder read errors.
    pub fn unread_counts(&self) -> Result<crate::UnreadCounts> {
        self.unread_counts_with_cancel(Arc::default())
    }

    /// Compute all unread counts from one read snapshot, with cancellation.
    ///
    /// # Errors
    /// Returns database errors or [Error::Cancelled].
    pub fn unread_counts_with_cancel(
        &self,
        cancel: Arc<AtomicBool>,
    ) -> Result<crate::UnreadCounts> {
        self.with_scan(cancel, None, |cancel, _| self.collect_unread(cancel, false))
    }

    /// Count unread and visible articles together on a background reader.
    ///
    /// # Errors
    /// Returns database errors or [Error::Cancelled].
    pub fn sidebar_counts(&self, cancel: Arc<AtomicBool>) -> Result<crate::UnreadCounts> {
        self.with_scan(cancel, None, |cancel, _| self.collect_unread(cancel, true))
    }
    fn collect_unread(&self, cancel: &AtomicBool, visible: bool) -> Result<crate::UnreadCounts> {
        use std::collections::HashMap;
        #[derive(Default)]
        struct Counter {
            last: Option<i64>,
            count: i64,
        }
        impl Counter {
            fn add(&mut self, id: i64) {
                if self.last != Some(id) {
                    self.last = Some(id);
                    self.count += 1;
                }
            }
        }
        struct Placement {
            archived: bool,
            direct: Counter,
            ancestors: Vec<usize>,
        }

        let snapshot = self
            .db
            .is_autocommit()
            .then(|| {
                rusqlite::Transaction::new_unchecked(
                    &self.db,
                    rusqlite::TransactionBehavior::Deferred,
                )
            })
            .transpose()?;
        let mut placements = HashMap::new();
        let mut path_index = HashMap::new();
        let mut ancestors = Vec::<(String, Counter)>::new();
        {
            let mut locations = self.db.prepare_cached(
                "SELECT f.id,f.archived,coalesce(p.path,'')
                FROM feeds f LEFT JOIN folder_paths p ON p.id=f.folder_id",
            )?;
            let mut rows = locations.query([])?;
            while let Some(r) = rows.next()? {
                let mut path: String = r.get(2)?;
                let mut slots = Vec::new();
                loop {
                    slots.push(*path_index.entry(path.clone()).or_insert_with(|| {
                        let index = ancestors.len();
                        ancestors.push((path.clone(), Counter::default()));
                        index
                    }));
                    let Some(split) = path.rfind('/') else {
                        break;
                    };
                    path.truncate(split);
                }
                placements.insert(
                    r.get::<_, i64>(0)?,
                    Placement {
                        archived: r.get(1)?,
                        direct: Counter::default(),
                        ancestors: slots,
                    },
                );
            }
        }

        // Only integer data in the hot scan. A single covering index provides
        // delivery feed IDs; folder paths and ancestry are hydrated once above.
        let branch = |index, hidden| {
            format!(
            "SELECT s.article_id,e.feed_id,{hidden},s.starred,s.read_later,s.acknowledged<a.revision
             FROM article_states s INDEXED BY {index} CROSS JOIN articles a ON a.id=s.article_id
             CROSS JOIN feed_entries e INDEXED BY delivery_feed_cover ON e.article_id=a.id
             WHERE s.read_at IS NULL AND s.hidden={hidden}"
        )
        };
        let mut stmt = self.db.prepare_cached(&format!(
            "{} UNION ALL {} ORDER BY 1 DESC",
            branch("unread_articles", 0),
            branch("hidden_articles", 1)
        ))?;
        let mut rows = stmt.query([])?;
        let mut out = crate::UnreadCounts::default();
        let mut last = None;
        let mut archived = false;
        let mut live = false;
        while let Some(r) = rows.next()? {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let id: i64 = r.get(0)?;
            let feed_id: i64 = r.get(1)?;
            let hidden: bool = r.get(2)?;
            if last != Some(id) {
                last = Some(id);
                archived = false;
                live = false;
                if !hidden {
                    out.starred += r.get::<_, i64>(3)?;
                    out.read_later += r.get::<_, i64>(4)?;
                }
            }
            let place = placements
                .get_mut(&feed_id)
                .ok_or(Error::Invalid("Missing delivery subscription"))?;
            if place.archived {
                if !archived && !hidden {
                    out.archived += 1;
                }
                archived = true;
                continue;
            }
            if !live {
                live = true;
                if hidden {
                    out.hidden += 1;
                } else {
                    out.total += 1;
                    out.unconfirmed += r.get::<_, i64>(5)?;
                }
            }
            if !hidden {
                place.direct.add(id);
                for &slot in &place.ancestors {
                    ancestors[slot].1.add(id);
                }
            }
        }
        drop(rows);
        drop(stmt);
        if visible {
            let mut all = Counter::default();
            let mut totals = (0..ancestors.len())
                .map(|_| Counter::default())
                .collect::<Vec<_>>();
            let mut direct = HashMap::<i64, Counter>::new();
            let mut stmt=self.db.prepare_cached("SELECT e.article_id,e.feed_id FROM feed_entries e INDEXED BY delivery_feed_cover CROSS JOIN article_states s ON s.article_id=e.article_id WHERE s.hidden=0 ORDER BY e.article_id")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let id = row.get(0)?;
                let feed = row.get(1)?;
                if let Some(place) = placements.get(&feed).filter(|p| !p.archived) {
                    all.add(id);
                    direct.entry(feed).or_default().add(id);
                    for &slot in &place.ancestors {
                        totals[slot].add(id);
                    }
                }
            }
            out.visible = all.count;
            out.visible_feeds = direct.into_iter().map(|(id, c)| (id, c.count)).collect();
            out.visible_folders = ancestors
                .iter()
                .zip(totals)
                .map(|((path, _), c)| (path.clone(), c.count))
                .collect();
        }
        drop(snapshot);
        for (feed, location) in placements {
            if location.direct.count > 0 {
                out.feeds.insert(feed, location.direct.count);
            }
        }
        for (path, counter) in ancestors {
            if counter.count > 0 {
                out.folders.insert(path, counter.count);
            }
        }
        Ok(out)
    }
}

impl Store {
    /// Refresh metadata in the caller's visible order. Missing articles are skipped,
    /// and content is never projected. The whole result uses one read snapshot.
    ///
    /// # Errors
    /// Reports errors reading the database.
    pub fn articles_by_id(&self, ids: &[i64]) -> Result<Vec<Article>> {
        let mut stmt = self.db.prepare_cached(&format!(
            "SELECT {ENTRY},'','','[]',{STATE},{TAGS},{SOURCES} FROM json_each(?1) requested
             CROSS JOIN articles a ON a.id=requested.value
             JOIN article_states s ON s.article_id=a.id JOIN feed_entries e ON e.id=a.representative
             ORDER BY requested.key"
        ))?;
        Ok(stmt
            .query_map([serde_json::to_string(ids)?], article)?
            .collect::<rusqlite::Result<_>>()?)
    }
}
