use crate::Scalar;
use crate::{Entry, Error, Feed, IngestReport, Result, Store, feeds::sensitive, query};
use perch_core::canonical_url;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::BTreeSet,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) fn persists(f: &Feed) -> bool {
    f.settings["persist_content"]
        .as_bool()
        .unwrap_or(f.auth.is_none())
}

fn digest(parts: &[&str]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    for s in parts {
        hash.update(&(s.len() as u64).to_le_bytes());
        hash.update(s.as_bytes());
    }
    *hash.finalize().as_bytes()
}

// Ignore decoration and repeated layout whitespace, but never discard whitespace
// in code or link targets (even if only the href, not the link label, changed).
fn substantive(html: &str) -> String {
    static HTML: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<(?:code|pre)\b[^>]*>.*?</(?:code|pre)\s*>|<[^>]*>"#)
            .expect("static tag regex")
    });
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(?:href|src)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
            .expect("static attribute regex")
    });
    let mut out = String::with_capacity(html.len());
    let mut end = 0;
    let mut space = false;
    let mut text = |s: &str, out: &mut String| {
        for c in html_escape::decode_html_entities(s).chars() {
            if c.is_whitespace() {
                space = !out.is_empty();
            } else {
                if space {
                    out.push(' ');
                }
                space = false;
                out.push(c);
            }
        }
    };
    for m in HTML.find_iter(html) {
        text(&html[end..m.start()], &mut out);
        let tag = m.as_str();
        if tag.contains("</") && !tag.starts_with("</") {
            out.push_str(tag);
        } else if let Some(attr) = URL.captures(tag)
            && let Some(url) = attr.iter().skip(1).flatten().next()
        {
            out.push_str(url.as_str());
        }
        end = m.end();
    }
    text(&html[end..], &mut out);
    out
}

pub(crate) fn represent(db: &Connection, id: i64) -> Result<()> {
    let choice:Option<(i64,String,String)>=db.prepare_cached(
        "SELECT e.id,perch_sort(e.title),perch_sort(f.title) FROM feed_entries e JOIN feeds f ON f.id=e.feed_id JOIN articles a ON a.id=e.article_id
         WHERE e.article_id=? ORDER BY f.archived,(a.chosen=1 AND a.representative=e.id) DESC,
         COALESCE(json_extract(f.settings,'$.priority'),0) DESC,e.quality DESC,e.id LIMIT 1")?
        .query_row([id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    if let Some((selected, title_key, feed_key)) = choice {
        db.prepare_cached("UPDATE articles
            SET chosen=CASE WHEN representative IS ?1 THEN chosen ELSE 0 END,
                representative=?1,title_key=?2,feed_key=?3
            WHERE id=?4 AND (representative IS NOT ?1 OR title_key IS NOT ?2 OR feed_key IS NOT ?3)")?
            .execute(params![selected,title_key,feed_key,id])?;
    } else {
        db.prepare_cached("DELETE FROM articles WHERE id=?")?
            .execute([id])?;
    }
    Ok(())
}

pub(crate) fn restrict(db: &Connection, feed_id: i64) -> Result<()> {
    let mut stmt = db.prepare("SELECT id,title,article_id FROM feed_entries WHERE feed_id=?")?;
    let mut rows = stmt.query([feed_id])?;
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        db.execute("DELETE FROM entry_contents WHERE entry_id=?", [id])?;
        db.execute("UPDATE feed_entries SET quality=0 WHERE id=?", [id])?;
        query::index(db, id, &row.get::<_, String>(1)?, "", "", true)?;
        represent(db, row.get(2)?)?;
    }
    Ok(())
}

// Embedded links are untrusted too. Strip common signed URLs from both the
// rendered text and search projection, preserving surrounding HTML structure.
fn redact(input: &str) -> std::borrow::Cow<'_, str> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)https?://[^\s'"<>]+"#).expect("static HTTP link expression")
    });
    if !(input.contains('?') || input.contains('@')) {
        return std::borrow::Cow::Borrowed(input);
    }
    LINK.replace_all(input, |m: &regex::Captures<'_>| {
        if sensitive(&html_escape::decode_html_entities(&m[0])) {
            "[private link]".to_owned()
        } else {
            m[0].to_owned()
        }
    })
}

fn incoming(
    db: &Connection,
    feed: &Feed,
    e: &Entry,
    now: i64,
    report: &mut IngestReport,
    mark_unread_on_update: bool,
) -> Result<()> {
    let omit_id = feed.settings["ignore_external_id"] == true;
    let fixed = feed.settings["fixed_url"] == true;
    let remote = e
        .external_id
        .as_deref()
        .filter(|s| !s.is_empty() && !omit_id);
    let safe_url = if sensitive(&e.url) { "" } else { &e.url };
    let canonical = if fixed { None } else { canonical_url(safe_url) };
    let ident = if let Some(key) = remote {
        digest(&["id", key])
    } else if let Some(key) = &canonical {
        digest(&["url", key])
    } else {
        digest(&[
            "fallback",
            &e.title,
            &e.author,
            &e.published.unwrap_or_default().to_string(),
        ])
    };
    if db
        .prepare_cached("SELECT 1 FROM entry_tombstones WHERE feed_id=? AND identity=?")?
        .exists(params![feed.id, ident])?
    {
        return Ok(());
    }
    let previous = db
        .prepare_cached(
            "SELECT id,article_id,content_hash FROM feed_entries WHERE feed_id=? AND identity=?",
        )?
        .query_row(params![feed.id, ident], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, [u8; 32]>(2)?,
            ))
        })
        .optional()?;
    let persist = persists(feed);
    let (summary, body) = if persist {
        (e.summary.as_str(), e.body.as_str())
    } else {
        ("", "")
    };
    let title = redact(&e.title);
    let author = redact(&e.author);
    let summary = redact(summary);
    let body = redact(body);
    let hash = digest(&[
        &substantive(&title),
        &substantive(&summary),
        &substantive(&body),
        canonical.as_deref().unwrap_or(safe_url),
    ]);
    let article=if let Some((_,article,old))=previous{
        if old!=hash{
            db.prepare_cached("UPDATE articles SET revision=revision+1,updated=? WHERE id=?")?.execute([now,article])?;
            if mark_unread_on_update {
                db.prepare_cached("UPDATE article_states SET read_at=NULL,manual_read=NULL WHERE article_id=?")?.execute([article])?;
            }
            report.updated.push(article);
        }
        article
    } else if let Some(url)=&canonical && let Some(article)=db.prepare_cached(
        "SELECT article_id FROM feed_entries WHERE canonical_url=? AND isolated=0 ORDER BY id LIMIT 1")?
        .query_row([url],|r|r.get(0)).optional()? {
        report.new_sources.push(article);
        article
    } else {
        db.prepare_cached("INSERT INTO articles(fetched,updated) VALUES(?,?)")?.execute([now,now])?;
        let article=db.last_insert_rowid();
        db.prepare_cached("INSERT INTO article_states(article_id,score) VALUES(?,?)")?.execute(params![article,feed.settings["score"].as_i64().unwrap_or_default().clamp(i32::MIN.into(),i32::MAX.into())])?;
        report.new.push(article);
        article
    };
    let id:i64=db.prepare_cached(
        "INSERT INTO feed_entries(article_id,feed_id,identity,external_id,title,url,canonical_url,author,published,content_hash,quality)
        VALUES(?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(feed_id,identity) DO UPDATE SET external_id=excluded.external_id,
        title=excluded.title,url=excluded.url,canonical_url=excluded.canonical_url,author=excluded.author,
        published=excluded.published,content_hash=excluded.content_hash,quality=excluded.quality RETURNING id")?
        .query_row(params![article,feed.id,ident,remote.filter(|s|!sensitive(s)&&persist),title.as_ref(),safe_url,canonical,author.as_ref(),e.published,hash,body.len().max(summary.len()) as i64],|r|r.get(0))?;
    if persist {
        let attachments: Vec<_> = e
            .attachments
            .iter()
            .filter(|a| !sensitive(&a.url))
            .collect();
        db.prepare_cached("INSERT INTO entry_contents(entry_id,summary,body,attachments) VALUES(?,?,?,?)
            ON CONFLICT(entry_id) DO UPDATE SET summary=excluded.summary,body=excluded.body,attachments=excluded.attachments")?
            .execute(params![id,summary.as_ref(),body.as_ref(),serde_json::to_string(&attachments)?])?;
    }
    query::index(db, id, &title, &summary, &body, previous.is_some())?;
    represent(db, article)?;
    Ok(())
}

impl Store {
    /// Insert or revise deliveries in a single, durable transaction.
    ///
    /// # Errors
    /// Returns errors on invalid source ID or failed writes; no partial batch is saved.
    pub fn ingest(&self, feed_id: i64, entries: &[Entry], now: i64) -> Result<IngestReport> {
        self.ingest_with_update_policy(feed_id, entries, now, false)
    }

    /// Insert or revise deliveries with the caller's current global setting.
    /// Only an explicit feed override can replace the inherited value; this
    /// method does not persist the inherited value into the feed.
    ///
    /// # Errors
    /// Returns errors on invalid source ID or failed writes; no partial batch is saved.
    pub fn ingest_with_update_policy(
        &self,
        feed_id: i64,
        entries: &[Entry],
        now: i64,
        inherited: bool,
    ) -> Result<IngestReport> {
        let db = self.write()?;
        let feed = self.feed(feed_id)?;
        let mark_unread = feed.settings["mark_unread_on_update"]
            .as_bool()
            .unwrap_or(inherited);
        let mut report = IngestReport::default();
        for e in entries {
            incoming(&db, &feed, e, now, &mut report, mark_unread)?;
        }
        let mut seen = BTreeSet::new();
        for ids in [
            &mut report.new,
            &mut report.updated,
            &mut report.new_sources,
        ] {
            ids.retain(|id| seen.insert(*id));
        }
        db.commit()?;
        Ok(report)
    }

    /// Make this delivery the preferred source for its article.
    ///
    /// # Errors
    /// Fails if the selected entry disappeared, or it is archived while
    /// the article still has a live source.
    pub fn choose_source(&self, entry_id: i64) -> Result<()> {
        let tx = self.write()?;
        let (article_id, archived): (i64, bool) = tx
            .prepare_cached(
                "SELECT e.article_id,f.archived FROM feed_entries e
             JOIN feeds f ON f.id=e.feed_id WHERE e.id=?",
            )?
            .query_row([entry_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .ok_or(Error::Invalid("Unknown delivery"))?;
        if archived
            && tx.scalar::<bool, _>(
                "SELECT EXISTS(SELECT 1 FROM feed_entries live JOIN feeds f ON f.id=live.feed_id
             WHERE live.article_id=? AND f.archived=0)",
                [article_id],
            )?
        {
            return Err(Error::Invalid(
                "An archived delivery cannot replace a live source",
            ));
        }
        tx.execute(
            "UPDATE articles SET chosen=1, representative=?1 WHERE id=?2",
            params![entry_id, article_id],
        )?;
        crate::order_keys::refresh(&tx, article_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Split a delivery and copy the current logical state. Reimporting does not remerge it.
    ///
    /// # Errors
    /// Rejects missing or single-source deliveries.
    pub fn separate(&self, entry_id: i64) -> Result<i64> {
        let tx = self.write()?;
        let old: i64 = tx.scalar("SELECT article_id FROM feed_entries WHERE id=?", [entry_id])?;
        if tx.scalar::<i64, _>(
            "SELECT count(*) FROM feed_entries WHERE article_id=?",
            [old],
        )? < 2
        {
            return Err(Error::Invalid("Only one delivery remains"));
        }
        tx.execute("INSERT INTO articles(fetched,updated,revision,representative) SELECT fetched,updated,revision,? FROM articles WHERE id=?",[entry_id,old])?;
        let new = tx.last_insert_rowid();
        // The new logical ID gets an independent read epoch, not the old
        // selection's token. The split trigger invalidates the old ID.
        tx.execute("INSERT INTO article_states(article_id,read_at,starred,read_later,hidden,acknowledged,score,manual_read,manual_star,manual_later,manual_hide,matched)
            SELECT ?,read_at,starred,read_later,hidden,acknowledged,score,manual_read,manual_star,manual_later,manual_hide,matched FROM article_states WHERE article_id=?",[new,old])?;
        tx.execute("INSERT INTO article_tags SELECT ?,name,automatic,manual FROM article_tags WHERE article_id=?",[new,old])?;
        tx.execute(
            "UPDATE feed_entries SET article_id=?,isolated=1 WHERE id=?",
            [new, entry_id],
        )?;
        represent(&tx, old)?;
        crate::order_keys::refresh(&tx, new)?;
        tx.commit()?;
        Ok(new)
    }

    /// Delete articles. Unless forgetting, retain identity hashes to prevent reimport.
    ///
    /// # Errors
    /// Rolls back on a failed deletion.
    pub fn delete(&self, ids: &[i64], forget: bool) -> Result<usize> {
        self.delete_with_cancel(ids, forget, Arc::new(AtomicBool::new(false)))
    }

    /// Delete articles and optionally preserve tombstones; cancel before commit.
    ///
    /// # Errors
    /// Returns [Error::Cancelled] when interrupted or a database error. No partial
    /// deletion is committed.
    pub fn delete_with_cancel(
        &self,
        ids: &[i64],
        forget: bool,
        cancel: Arc<AtomicBool>,
    ) -> Result<usize> {
        self.write_with_cancel(cancel, |tx,cancel| {
        let mut n = 0;
        for &id in ids {
            if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
            if !forget {
                tx.prepare_cached("INSERT OR IGNORE INTO entry_tombstones SELECT feed_id,identity,CAST(unixepoch('subsec')*1000 AS INTEGER),'delete' FROM feed_entries WHERE article_id=?")?.execute([id])?;
            }
            n += tx
                .prepare_cached("DELETE FROM articles WHERE id=?")?
                .execute([id])?;
        }
            Ok(n)
        })
    }

    /// Enforce per-feed retention, never evict unread, saved, changed or manually tagged articles.
    ///
    /// # Errors
    /// Fails atomically on invalid retention or database errors.
    pub fn prune(&self, now: i64, days: Option<i64>, max_articles: Option<i64>) -> Result<usize> {
        let tx = self.write()?;
        let mut n = 0;
        for f in self.feeds()? {
            let setting = |k: &str, global| match f.settings.get(k) {
                Some(serde_json::Value::Null) => Ok(None),
                Some(v) => v
                    .as_i64()
                    .map(Some)
                    .ok_or(Error::Invalid("Invalid retention override")),
                None => Ok(global),
            };
            let days = setting("retention_days", days)?;
            let cap = setting("max_articles", max_articles)?;
            if days.is_some_and(|n| n < 0) || cap.is_some_and(|n| n < 0) {
                return Err(Error::Invalid("Negative retention"));
            }
            if days.is_none() && cap.is_none() {
                continue;
            }
            let cutoff = days.map(|d| now.saturating_sub(d.saturating_mul(86400000)));
            let affected=tx.prepare(
                "WITH ranked AS (SELECT e.id,e.article_id,row_number() OVER(ORDER BY a.fetched DESC,a.id DESC) AS pos
                 FROM feed_entries e JOIN articles a ON e.article_id=a.id WHERE e.feed_id=?)
                 SELECT e.id,a.id FROM ranked e JOIN articles a ON a.id=e.article_id JOIN article_states s ON s.article_id=a.id
                 WHERE s.read_at IS NOT NULL AND s.starred=0 AND s.read_later=0 AND s.acknowledged=a.revision
                 AND (s.read_at<=? OR e.pos>?) AND NOT EXISTS (SELECT 1 FROM article_tags t WHERE t.article_id=a.id AND t.manual=1)")?
                 .query_map(params![f.id,cutoff,cap],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<Vec<(i64,i64)>>>()?;
            for (entry, article) in affected {
                tx.prepare_cached("INSERT OR IGNORE INTO entry_tombstones SELECT feed_id,identity,?,'retention' FROM feed_entries WHERE id=?")?.execute([now,entry])?;
                n += tx
                    .prepare_cached("DELETE FROM feed_entries WHERE id=?")?
                    .execute([entry])?;
                represent(&tx, article)?;
            }
        }
        tx.commit()?;
        Ok(n)
    }
}
