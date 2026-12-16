use crate::{Change, ChangePlan, Error, Result, Scalar, Store, UnreadCounts};
use perch_core::{Effects, Manual, normalize};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_BYTES: u64 = 256 * 1024 * 1024;

fn enforce_budget(required: u64, limit: u64) -> Result<()> {
    if required > limit {
        return Err(Error::UndoBudgetExceeded { required, limit });
    }
    Ok(())
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn field(change: &Change) -> Option<(&'static str, bool)> {
    match *change {
        Change::Read(value) => Some(("read", value)),
        Change::Star(value) => Some(("star", value)),
        Change::Later(value) => Some(("later", value)),
        Change::Hide(value) => Some(("hidden", value)),
        _ => None,
    }
}

fn begin(db: &Connection, kind: &str) -> Result<i64> {
    db.execute("INSERT INTO operations(kind) VALUES(?)", [kind])?;
    Ok(db.last_insert_rowid())
}
fn finish(db: &Connection, op: i64, count: usize) -> Result<usize> {
    if count == 0 {
        db.execute("DELETE FROM operations WHERE id=?", [op])?;
        return Ok(0);
    }
    let bytes:i64=db.scalar("SELECT sum(48+coalesce(length(CAST(old_value AS BLOB)),0)+coalesce(length(CAST(new_value AS BLOB)),0)) FROM deltas WHERE op=?",[op])?;
    enforce_budget(bytes as u64, MAX_BYTES)?;
    db.execute("UPDATE operations SET bytes=? WHERE id=?", [bytes, op])?;
    db.execute("DELETE FROM operations WHERE applied=0", [])?;
    db.execute("DELETE FROM operations WHERE id IN (SELECT id FROM (
        SELECT id,row_number() OVER by_newest AS pos,sum(bytes) OVER by_newest AS total FROM operations
        WINDOW by_newest AS (ORDER BY id DESC)) WHERE pos>100 OR total>?)",[MAX_BYTES as i64])?;
    Ok(count)
}

// SQL fragments are selected from a closed list, even when reading a history
// record from a backup. Applying a delta never touches content or revision.
fn fields(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "read" => Some(("read_at", "manual_read")),
        "star" => Some(("starred", "manual_star")),
        "later" => Some(("read_later", "manual_later")),
        "hidden" => Some(("hidden", "manual_hide")),
        _ => None,
    }
}
fn replay_simple(db: &Connection, op: i64, kind: &str, forward: bool) -> Result<usize> {
    let (column, pin) = fields(kind).ok_or(Error::Invalid("Unknown history field"))?;
    let (from, to) = if forward {
        ("old", "new")
    } else {
        ("new", "old")
    };
    let n=db.execute(&format!("UPDATE article_states AS s SET {column}=d.{to}_value,{pin}=d.{to}_override
        FROM deltas d WHERE d.op=? AND d.article_id=s.article_id AND s.{column} IS d.{from}_value AND s.{pin} IS d.{from}_override"),[op])?;
    if n as i64 != db.scalar::<i64, _>("SELECT count(*) FROM deltas WHERE op=?", [op])? {
        return Err(Error::Conflict);
    }
    Ok(n)
}
fn stage_selection(db: &Connection, ids: &[i64], cancel: &AtomicBool) -> Result<usize> {
    db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS selection(id INTEGER PRIMARY KEY) STRICT; DELETE FROM selection;")?;
    let mut total = 0;
    if ids.len() <= 64 {
        let mut add = db.prepare_cached("INSERT OR IGNORE INTO selection VALUES(?)")?;
        for id in ids {
            check_cancel(cancel)?;
            total += add.execute([id])?;
        }
    } else {
        // serde_json encodes an i64 array as integral JSON tokens. Batching
        // preserves duplicate suppression across every chunk while keeping
        // the statement count and per-chunk serialization bounded.
        let mut add =
            db.prepare_cached("INSERT OR IGNORE INTO selection SELECT value FROM json_each(?)")?;
        for group in ids.chunks(4096) {
            check_cancel(cancel)?;
            total += add.execute([serde_json::to_string(group)?])?;
        }
    }
    // Keep the selection outermost: a sparse mutation should not scan every article.
    if db.scalar::<i64, _>(
        "SELECT count(*) FROM selection x CROSS JOIN article_states s ON s.article_id=x.id",
        [],
    )? != total as i64
    {
        return Err(Error::Invalid("Selection contains a missing article"));
    }
    Ok(total)
}

fn simple_new(kind: &str) -> &'static str {
    if kind == "read" {
        "CASE WHEN ?1 THEN coalesce(s.read_at,?2) ELSE NULL END"
    } else {
        "?1"
    }
}

fn delta_bytes(column: &str, new: &str) -> String {
    format!(
        "48+coalesce(length(CAST(s.{column} AS BLOB)),0)+
        coalesce(length(CAST(({new}) AS BLOB)),0)"
    )
}

fn simple(
    db: &Connection,
    kind: &str,
    value: bool,
    now: i64,
    selected: usize,
    mode: Mode,
) -> Result<ChangePlan> {
    let (column, pin) = fields(kind).ok_or(Error::Invalid("Unknown state field"))?;
    let new = simple_new(kind);
    let scope = format!(
        "FROM selection x CROSS JOIN article_states s ON s.article_id=x.id
        WHERE s.{pin} IS NOT ?1 OR s.{column} IS NOT ({new})"
    );
    let args = params![value, now];
    let values = &args[..if kind == "read" { 2 } else { 1 }];
    let (changed, undo_bytes) = if mode != Mode::Untracked {
        let estimate = delta_bytes(column, new);
        db.prepare_cached(&format!(
            "SELECT count(*),coalesce(sum({estimate}),0) {scope}"
        ))?
        .query_row(values, |row| {
            Ok((row.get::<_, i64>(0)? as usize, row.get::<_, i64>(1)? as u64))
        })?
    } else {
        (0, 0)
    };
    let mut plan = ChangePlan {
        selected,
        changed,
        undo_bytes,
        undo_limit: MAX_BYTES,
    };
    if kind == "read" && !value && mode != Mode::Plan && changed < selected {
        // A repeated explicit unread is still an instruction not to let an
        // already queued dwell override it. The normal update omits these
        // no-ops, so invalidate only their tokens without inventing history.
        db.execute(
            "UPDATE article_states SET read_epoch=read_epoch+1
             WHERE article_id IN (SELECT id FROM selection)
               AND read_at IS NULL AND manual_read=0",
            [],
        )?;
    }
    match mode {
        Mode::Plan => {}
        Mode::Tracked(limit) => {
            enforce_budget(undo_bytes, limit)?;
            if changed > 0 {
                let op = begin(db, kind)?;
                let sql = format!("INSERT INTO deltas(op,article_id,old_value,new_value,old_override,new_override)
                    SELECT ?{},s.article_id,s.{column},{new},s.{pin},?1 {scope}",values.len()+1);
                let mut bound = values.to_vec();
                bound.push(&op);
                db.prepare_cached(&sql)?.execute(&*bound)?;
                finish(db, op, replay_simple(db, op, kind, true)?)?;
            }
        }
        Mode::Untracked => {
            let temp = "CREATE TEMP TABLE IF NOT EXISTS changed_targets(id INTEGER PRIMARY KEY) STRICT; DELETE FROM changed_targets;";
            db.execute_batch(temp)?;
            db.prepare_cached(&format!(
                "INSERT INTO changed_targets SELECT s.article_id {scope}"
            ))?
            .execute(values)?;
            plan.changed = db
                .prepare_cached(&format!(
                    "UPDATE article_states AS s SET {column}=({new}),{pin}=?1
                FROM changed_targets x WHERE s.article_id=x.id"
                ))?
                .execute(values)?;
            if plan.changed > 0 {
                forget_conflicting_history(db)?;
            }
            db.execute("DELETE FROM changed_targets", [])?;
        }
    }
    Ok(plan)
}

fn forget_conflicting_history(db: &Connection) -> Result<()> {
    // Start a new redo branch and conservatively remove entire operations
    // touching changed articles. No stale operation from the old branch can
    // apply on top of the explicitly untracked write.
    db.execute_batch(
        "DELETE FROM operations WHERE applied=0;
        DELETE FROM operations WHERE id IN (
            SELECT DISTINCT d.op FROM deltas d
            WHERE d.article_id IN (SELECT x.id FROM changed_targets x)
        );",
    )?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Plan,
    Tracked(u64),
    Untracked,
}

type Snapshot = BTreeMap<String, Value>;

fn snapshot(db: &Connection, id: i64) -> Result<Snapshot> {
    let data:String=db.scalar("SELECT json_object('read_at',read_at,'starred',starred,'read_later',read_later,
        'hidden',hidden,'acknowledged',acknowledged,'score',score,'manual_read',manual_read,'manual_star',manual_star,
        'manual_later',manual_later,'manual_hide',manual_hide,'matched',matched) FROM article_states WHERE article_id=?",[id])?;
    let mut state: Snapshot = serde_json::from_str(&data)?;
    let mut tags =
        db.prepare_cached("SELECT name,automatic,manual FROM article_tags WHERE article_id=?")?;
    let mut rows = tags.query([id])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let auto: i64 = row.get(1)?;
        let manual: Option<i64> = row.get(2)?;
        state.insert(format!("tag:{name}"), serde_json::json!([auto, manual]));
    }
    Ok(state)
}
fn diff(mut before: Snapshot, mut after: Snapshot) -> (Snapshot, Snapshot) {
    for k in before.keys() {
        after.entry(k.clone()).or_insert(Value::Null);
    }
    for k in after.keys() {
        before.entry(k.clone()).or_insert(Value::Null);
    }
    before.retain(|k, v| after.get(k) != Some(v));
    after.retain(|k, _| before.contains_key(k));
    (before, after)
}

fn insert_patch(db: &Connection, op: i64, id: i64, before: &str, after: &str) -> Result<usize> {
    Ok(db
        .prepare_cached("INSERT INTO deltas(op,article_id,old_value,new_value) VALUES(?,?,?,?)")?
        .execute(params![op, id, before, after])?)
}

fn replay_patch(db: &Connection, id: i64, current: Snapshot, wanted: Snapshot) -> Result<()> {
    let state = snapshot(db, id).map_err(|_| Error::Conflict)?;
    if current.keys().ne(wanted.keys())
        || current
            .iter()
            .any(|(k, v)| state.get(k).unwrap_or(&Value::Null) != v)
    {
        return Err(Error::Conflict);
    }
    for (k, v) in wanted {
        if let Some(tag) = k.strip_prefix("tag:") {
            db.execute(
                "DELETE FROM article_tags WHERE article_id=? AND name=?",
                params![id, tag],
            )?;
            if !v.is_null() {
                db.execute(
                    "INSERT INTO article_tags(article_id,name,automatic,manual) VALUES(?,?,?,?)",
                    params![id, tag, v[0].as_i64(), v[1].as_i64()],
                )?;
            }
        } else if matches!(
            k.as_str(),
            "read_at"
                | "starred"
                | "read_later"
                | "hidden"
                | "acknowledged"
                | "score"
                | "manual_read"
                | "manual_star"
                | "manual_later"
                | "manual_hide"
                | "matched"
        ) {
            db.execute(
                &format!("UPDATE article_states SET {k}=? WHERE article_id=?"),
                params![
                    match v {
                        Value::String(text) => rusqlite::types::Value::Text(text),
                        Value::Null => rusqlite::types::Value::Null,
                        other => rusqlite::types::Value::Integer(
                            other
                                .as_i64()
                                .ok_or(Error::Invalid("Invalid history value"))?
                        ),
                    },
                    id
                ],
            )?;
        } else {
            return Err(Error::Invalid("Invalid history delta"));
        }
    }
    Ok(())
}

fn replay(db: &Connection, forward: bool) -> Result<usize> {
    let order = if forward { "ASC" } else { "DESC" };
    let Some((op, kind)) = db
        .query_row(
            &format!("SELECT id,kind FROM operations WHERE applied=? ORDER BY id {order} LIMIT 1"),
            [!forward],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    else {
        return Ok(0);
    };
    let count = if kind == "patch" {
        let mut stmt =
            db.prepare("SELECT article_id,old_value,new_value FROM deltas WHERE op=?")?;
        let mut rows = stmt.query([op])?;
        let mut n = 0;
        while let Some(r) = rows.next()? {
            let old = serde_json::from_str(&r.get::<_, String>(1)?)?;
            let new = serde_json::from_str(&r.get::<_, String>(2)?)?;
            let (from, to) = if forward { (old, new) } else { (new, old) };
            replay_patch(db, r.get(0)?, from, to)?;
            n += 1;
        }
        n
    } else {
        replay_simple(db, op, &kind, forward)?
    };
    db.execute(
        "UPDATE operations SET applied=? WHERE id=?",
        params![forward, op],
    )?;
    Ok(count)
}

fn tag_name(raw: &str) -> Result<String> {
    let name = normalize(raw.trim());
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(Error::Invalid("Invalid tag"));
    }
    Ok(name)
}

fn edit_tag(db: &Connection, id: i64, name: &str, value: bool) -> Result<()> {
    let name = tag_name(name)?;
    db.prepare_cached(
        "INSERT INTO article_tags(article_id,name,manual) VALUES(?,?,?)
        ON CONFLICT(article_id,name) DO UPDATE SET manual=excluded.manual",
    )?
    .execute(params![id, name, value])?;
    Ok(())
}

fn project_tag(state: &mut Snapshot, name: &str, value: bool) -> Result<()> {
    let name = tag_name(name)?;
    let item = state
        .entry(format!("tag:{name}"))
        .or_insert(serde_json::json!([0, null]));
    item[1] = i64::from(value).into();
    Ok(())
}

fn edit(db: &Connection, id: i64, change: &Change, now: i64) -> Result<()> {
    match change {
        Change::HideRead => {
            db.prepare_cached("UPDATE article_states SET hidden=1,manual_hide=1,read_at=coalesce(read_at,?),manual_read=1 WHERE article_id=?")?.execute([now,id])?;
        }
        Change::Acknowledge | Change::Open => {
            db.prepare_cached("UPDATE article_states SET acknowledged=(SELECT revision FROM articles WHERE id=?1) WHERE article_id=?1")?.execute([id])?;
            if matches!(change, Change::Open) {
                db.prepare_cached("UPDATE article_states SET read_at=coalesce(read_at,?),manual_read=1 WHERE article_id=?")?.execute([now,id])?;
            }
        }
        Change::AddTag(name) | Change::RemoveTag(name) => {
            edit_tag(db, id, name, matches!(change, Change::AddTag(_)))?;
        }
        Change::PatchTags(tags) => {
            for (name, value) in tags {
                edit_tag(db, id, name, *value)?;
            }
        }
        Change::Reset => {
            db.prepare_cached("UPDATE article_states SET manual_read=NULL,manual_star=NULL,manual_later=NULL,manual_hide=NULL WHERE article_id=?")?.execute([id])?;
            db.prepare_cached("DELETE FROM article_tags WHERE article_id=? AND automatic=0")?
                .execute([id])?;
            db.prepare_cached("UPDATE article_tags SET manual=NULL WHERE article_id=?")?
                .execute([id])?;
        }
        _ => return Err(Error::Invalid("Invalid compound change")),
    }
    Ok(())
}

fn planned_patch(
    db: &Connection,
    id: i64,
    change: &Change,
    now: i64,
) -> Result<Option<(String, String)>> {
    let before = snapshot(db, id)?;
    let mut after = before.clone();
    if matches!(change, Change::Acknowledge | Change::Open) {
        let revision: i64 = db.scalar("SELECT revision FROM articles WHERE id=?", [id])?;
        after.insert("acknowledged".into(), revision.into());
    }
    if matches!(change, Change::HideRead | Change::Open) {
        if after["read_at"].is_null() {
            after.insert("read_at".into(), now.into());
        }
        after.insert("manual_read".into(), 1.into());
    }
    match change {
        Change::HideRead => {
            after.insert("hidden".into(), 1.into());
            after.insert("manual_hide".into(), 1.into());
        }
        Change::AddTag(name) | Change::RemoveTag(name) => {
            project_tag(&mut after, name, matches!(change, Change::AddTag(_)))?;
        }
        Change::PatchTags(tags) => {
            for (name, value) in tags {
                project_tag(&mut after, name, *value)?;
            }
        }
        Change::Reset => {
            for k in ["manual_read", "manual_star", "manual_later", "manual_hide"] {
                after.insert(k.into(), Value::Null);
            }
            after.retain(|k, v| !k.starts_with("tag:") || v[0].as_i64() != Some(0));
            for (k, v) in &mut after {
                if k.starts_with("tag:") {
                    v[1] = Value::Null;
                }
            }
        }
        _ => {}
    }
    let (before, after) = diff(before, after);
    if before.is_empty() {
        Ok(None)
    } else {
        Ok(Some((
            serde_json::to_string(&before)?,
            serde_json::to_string(&after)?,
        )))
    }
}

fn compound(
    db: &Connection,
    change: &Change,
    now: i64,
    selected: usize,
    mode: Mode,
    cancel: &AtomicBool,
) -> Result<ChangePlan> {
    let mut plan = ChangePlan {
        selected,
        undo_limit: MAX_BYTES,
        ..Default::default()
    };
    let op = match mode {
        Mode::Tracked(_) if selected > 0 => Some(begin(db, "patch")?),
        Mode::Untracked => {
            db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS changed_targets(id INTEGER PRIMARY KEY) STRICT; DELETE FROM changed_targets;")?;
            None
        }
        _ => None,
    };
    let mut stmt = db.prepare_cached("SELECT id FROM selection ORDER BY id")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        check_cancel(cancel)?;
        let id = r.get(0)?;
        let Some((before, after)) = planned_patch(db, id, change, now)? else {
            continue;
        };
        plan.changed += 1;
        plan.undo_bytes += 48 + (before.len() + after.len()) as u64;
        if let (Mode::Tracked(limit), Some(op)) = (mode, op) {
            enforce_budget(plan.undo_bytes, limit)?;
            insert_patch(db, op, id, &before, &after)?;
        }
        if mode != Mode::Plan {
            edit(db, id, change, now)?;
        }
        if mode == Mode::Untracked {
            db.prepare_cached("INSERT INTO changed_targets VALUES(?)")?
                .execute([id])?;
        }
    }
    if let Some(op) = op {
        finish(db, op, plan.changed)?;
    }
    if mode == Mode::Untracked {
        if plan.changed > 0 {
            forget_conflicting_history(db)?;
        }
        db.execute("DELETE FROM changed_targets", [])?;
    }
    Ok(plan)
}

// The touched logical article was visible and unread before the update.
// Match collect_unread's deduplication, including an archived and a live
// delivery of the same story. Walk only its own feeds and ancestor chains,
// never the global unread index or a materialized tree of every folder.
fn dwell_impact(db: &Connection, id: i64) -> Result<UnreadCounts> {
    let mut statement = db.prepare_cached(
        "SELECT f.id,f.archived,s.starred,s.read_later,s.acknowledged<a.revision,
            CASE WHEN f.archived OR f.folder_id IS NULL THEN '' ELSE (
                WITH RECURSIVE chain(parent,path) AS (
                    SELECT parent_id,name FROM folders WHERE id=f.folder_id
                    UNION ALL
                    SELECT p.parent_id,p.name||'/'||c.path
                    FROM chain c JOIN folders p ON p.id=c.parent
                ) SELECT path FROM chain WHERE parent IS NULL
            ) END
         FROM article_states s CROSS JOIN articles a ON a.id=s.article_id
         CROSS JOIN feed_entries e INDEXED BY delivery_feed_cover ON e.article_id=a.id
         CROSS JOIN feeds f ON f.id=e.feed_id
         WHERE s.article_id=?",
    )?;
    let mut rows = statement.query([id])?;
    let mut impact = UnreadCounts::default();
    while let Some(row) = rows.next()? {
        impact.starred = row.get(2)?;
        impact.read_later = row.get(3)?;
        if row.get::<_, bool>(1)? {
            impact.archived = 1;
            continue;
        }
        impact.total = 1;
        impact.unconfirmed = row.get(4)?;
        impact.feeds.insert(row.get(0)?, 1);
        let mut path: String = row.get(5)?;
        loop {
            impact.folders.insert(path.clone(), 1);
            let Some(end) = path.rfind('/') else {
                break;
            };
            path.truncate(end);
        }
    }
    if impact.total == 0 && impact.archived == 0 {
        return Err(Error::Invalid("Selected article has no deliveries"));
    }
    Ok(impact)
}

impl Store {
    /// Conditionally mark one logical article read after a continuous dwell.
    /// The epoch must come from the selected row, not a fresh lookup at expiry.
    /// Pending updates, explicit overrides and Undo/Redo history are untouched.
    /// Returns the exact sparse unread-count decrement, or `None` on stale,
    /// hidden, already-read, removed or cancelled selections.
    ///
    /// The authorization callback runs after writer admission and immediately
    /// before commit. It must be fast and never access the database. Returning
    /// `None` rolls back; the last successful permission guard lives through
    /// commit. As elsewhere, cancellation after this boundary cannot undo it.
    ///
    /// # Errors
    /// Reports a read-only profile, missing delivery or database failure.
    ///
    /// ```
    /// # fn example(db: &perch_storage::Store, selected: &perch_storage::Article,
    /// #            now_ms: i64) -> perch_storage::Result<()> {
    /// let delta = db.auto_mark_read(selected.id, selected.read_epoch, now_ms, || Some(()))?;
    /// # Ok(()) }
    /// ```
    pub fn auto_mark_read<G>(
        &self,
        id: i64,
        read_epoch: i64,
        now: i64,
        authorize: impl Fn() -> Option<G>,
    ) -> Result<Option<UnreadCounts>> {
        let tx = self.write()?;
        if authorize().is_none() {
            return Ok(None);
        }
        let changed = tx.execute(
            "UPDATE article_states SET read_at=?1
             WHERE article_id=?2 AND read_epoch=?3 AND read_at IS NULL AND hidden=0",
            params![now, id, read_epoch],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let impact = dwell_impact(&tx, id)?;
        let Some(_permit) = authorize() else {
            return Ok(None);
        };
        tx.commit()?;
        Ok(Some(impact))
    }

    /// Remove stale logical article IDs while retaining selection order and duplicates.
    /// Processes bounded chunks in one read snapshot without loading article metadata.
    ///
    /// # Errors
    /// Invalid database data or cancellation stops the operation.
    pub fn filter_existing_ids(&self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<i64>> {
        check_cancel(cancel)?;
        let owned = self
            .db
            .is_autocommit()
            .then(|| {
                rusqlite::Transaction::new_unchecked(
                    &self.db,
                    rusqlite::TransactionBehavior::Deferred,
                )
            })
            .transpose()?;
        let mut found = Vec::new();
        let mut stmt = self.db.prepare_cached(
            "SELECT a.id FROM json_each(?1) x
            CROSS JOIN articles a ON a.id=x.value ORDER BY x.key",
        )?;
        for chunk in ids.chunks(4096) {
            check_cancel(cancel)?;
            let mut rows = stmt.query([serde_json::to_string(chunk)?])?;
            while let Some(row) = rows.next()? {
                found.push(row.get(0)?);
            }
        }
        check_cancel(cancel)?;
        drop(owned);
        Ok(found)
    }

    /// Check the stored effect provenance for a specific stable rule ID (not its display name).
    ///
    /// # Errors
    /// Reports missing article states, invalid provenance records or read errors.
    pub fn previously_matched_rule(&self, id: i64, name: &str) -> Result<bool> {
        Ok(self
            .rule_reasons(id)?
            .iter()
            .any(|reason| reason.rule_id == name))
    }

    /// Return the stored per-rule provenance, without article text.
    ///
    /// # Errors
    /// Fails for a missing state, malformed provenance or SQLite read error.
    pub fn rule_reasons(&self, id: i64) -> Result<Vec<perch_core::Reason>> {
        let raw: String = self.db.scalar(
            "SELECT matched FROM article_states WHERE article_id=?",
            [id],
        )?;
        Ok(serde_json::from_str(&raw)?)
    }

    /// Capture manual field and tag overrides for a rule evaluation.
    ///
    /// # Errors
    /// Fails if the article is missing.
    pub fn manual(&self, id: i64) -> Result<Manual> {
        let mut m=self.db.prepare_cached("SELECT manual_read,manual_star,manual_later,manual_hide FROM article_states WHERE article_id=?")?.query_row([id],|r|
            Ok(Manual{read:r.get(0)?,starred:r.get(1)?,read_later:r.get(2)?,hidden:r.get(3)?,..Default::default()}))?;
        m.tags = self
            .db
            .prepare_cached(
                "SELECT name,manual FROM article_tags WHERE article_id=? AND manual IS NOT NULL",
            )?
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(m)
    }

    /// Resolve visible unread IDs for a whole-profile or single-feed mutation.
    /// This does not sort by display keys or read any delivery content. Results
    /// deduplicate multiple deliveries in the same feed and exclude archives.
    ///
    /// # Errors
    /// Returns cancellation and SQLite read errors.
    pub fn unread_targets(&self, feed: Option<i64>, cancel: Arc<AtomicBool>) -> Result<Vec<i64>> {
        check_cancel(&cancel)?;
        let sql = if feed.is_some() {
            "SELECT e.article_id FROM feed_entries e INDEXED BY source_articles
             CROSS JOIN article_states s ON s.article_id=e.article_id
             WHERE e.feed_id=?1 AND s.read_at IS NULL AND s.hidden=0
                AND EXISTS(SELECT 1 FROM feeds WHERE id=?1 AND archived=0)
             GROUP BY e.article_id ORDER BY e.article_id"
        } else {
            "SELECT s.article_id FROM article_states s INDEXED BY unread_articles
             WHERE s.read_at IS NULL AND s.hidden=0
               AND (NOT EXISTS(SELECT 1 FROM feeds WHERE archived=1)
                   OR EXISTS(SELECT 1 FROM feed_entries e JOIN feeds f ON f.id=e.feed_id
                       WHERE e.article_id=s.article_id AND f.archived=0))
             ORDER BY s.article_id"
        };
        let mut stmt = self.db.prepare_cached(sql)?;
        *self.signal.lock().map_err(|_| Error::Cancelled)? = Some((cancel.clone(), None));
        let work = (|| {
            let mut rows = match feed {
                Some(feed) => stmt.query([feed])?,
                None => stmt.query([])?,
            };
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? {
                check_cancel(&cancel)?;
                ids.push(row.get(0)?);
            }
            Ok(ids)
        })();
        *self.signal.lock().map_err(|_| Error::Cancelled)? = None;
        check_cancel(&cancel)?;
        work
    }

    /// Count effective memberships for distinct selected IDs without loading
    /// articles. Includes absent labels from the known catalog as zero counts;
    /// those suggestions are capped at 1,024 including the present labels.
    ///
    /// # Errors
    /// Returns cancellation or a read error. Resolves at most 1,024 labels
    /// present on the selection; use individual tag commands for larger sets.
    pub fn selection_tag_counts(
        &self,
        ids: &[i64],
        cancel: Arc<AtomicBool>,
    ) -> Result<(usize, BTreeMap<String, usize>)> {
        const MAX_LABELS: usize = 1024;
        check_cancel(&cancel)?;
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
        *self.signal.lock().map_err(|_| Error::Cancelled)? = Some((cancel.clone(), None));
        let result = (|| {
            let mut counts = BTreeMap::new();
            let mut visible = 0usize;
            let mut members = self.db.prepare_cached(
                "SELECT t.name,count(*) FROM json_each(?1) x
                    CROSS JOIN article_tags t ON t.article_id=x.value AND coalesce(t.manual,t.automatic)=1
                    GROUP BY t.name LIMIT ?2",
            )?;
            let mut present = self.db.prepare_cached(
                "SELECT count(*) FROM json_each(?1) x CROSS JOIN articles a ON a.id=x.value",
            )?;
            for group in ids.chunks(4096) {
                check_cancel(&cancel)?;
                let input = serde_json::to_string(group)?;
                visible += present.query_row([&input], |r| r.get::<_, i64>(0))? as usize;
                let mut rows = members.query(params![input, (MAX_LABELS + 1) as i64])?;
                while let Some(row) = rows.next()? {
                    *counts.entry(row.get::<_, String>(0)?).or_insert(0) +=
                        row.get::<_, i64>(1)? as usize;
                    if counts.len() > MAX_LABELS {
                        return Err(Error::Invalid(
                            "More than 1,024 selected labels; use an individual tag command",
                        ));
                    }
                }
            }
            // Indexed successor lookups avoid scanning every membership of a
            // common tag just to enumerate the next distinct global name.
            let mut catalog = self.db.prepare_cached(
                "WITH RECURSIVE used(name) AS (
                    SELECT (SELECT min(name) FROM article_tags)
                    UNION ALL SELECT (SELECT min(t.name) FROM article_tags t WHERE t.name>used.name)
                    FROM used WHERE used.name IS NOT NULL LIMIT ?1
                 )
                 SELECT name FROM (
                    SELECT name FROM (SELECT name FROM tags ORDER BY name LIMIT ?1)
                    UNION SELECT name FROM used WHERE name IS NOT NULL
                 ) ORDER BY name LIMIT ?1",
            )?;
            let mut rows = catalog.query([(MAX_LABELS + 1) as i64])?;
            while counts.len() < MAX_LABELS {
                let Some(row) = rows.next()? else { break };
                counts
                    .entry(normalize(&row.get::<_, String>(0)?))
                    .or_insert(0);
            }
            Ok((visible, counts))
        })();
        *self.signal.lock().map_err(|_| Error::Cancelled)? = None;
        drop(snapshot);
        check_cancel(&cancel)?;
        result
    }

    /// Resolve still-live IDs and preview a simple flag change in one read
    /// snapshot. The returned IDs are sorted and unique. No temporary table
    /// writes, state mutations or history mutations occur. Compound changes
    /// return their original IDs and no estimate; use [Self::plan_change].
    ///
    /// # Errors
    /// Returns cancellation, invalid stored data or SQLite read errors.
    pub fn plan_live_simple_change(
        &self,
        mut ids: Vec<i64>,
        change: &Change,
        now: i64,
        cancel: Arc<AtomicBool>,
    ) -> Result<(Vec<i64>, Option<ChangePlan>)> {
        check_cancel(&cancel)?;
        let Some((kind, desired)) = field(change) else {
            return Ok((ids, None));
        };
        let (column, pin) = fields(kind).ok_or(Error::Invalid("Unknown state field"))?;
        let new = simple_new(kind);
        let estimate = delta_bytes(column, new);
        ids.sort_unstable();
        ids.dedup();
        check_cancel(&cancel)?;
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
        let mut stmt = self.db.prepare_cached(&format!(
            "SELECT s.article_id,
                    CASE WHEN s.{pin} IS NOT ?1 OR s.{column} IS NOT ({new})
                         THEN ({estimate}) ELSE 0 END
             FROM json_each(?3) x
             CROSS JOIN article_states s ON s.article_id=x.value
             ORDER BY x.key"
        ))?;
        *self.signal.lock().map_err(|_| Error::Cancelled)? = Some((cancel.clone(), None));
        let work = (|| {
            let mut plan = ChangePlan {
                undo_limit: MAX_BYTES,
                ..ChangePlan::default()
            };
            const PLAN_CHUNK: usize = 4096;
            for start in (0..ids.len()).step_by(PLAN_CHUNK) {
                check_cancel(&cancel)?;
                // Compact in place only after serializing this input chunk.
                // The output prefix never reaches the next input chunk.
                let input = serde_json::to_string(&ids[start..ids.len().min(start + PLAN_CHUNK)])?;
                let mut rows = stmt.query(params![desired, now, input])?;
                while let Some(row) = rows.next()? {
                    let bytes = row.get::<_, i64>(1)? as u64;
                    plan.undo_bytes = plan.undo_bytes.saturating_add(bytes);
                    plan.changed += usize::from(bytes != 0);
                    ids[plan.selected] = row.get(0)?;
                    plan.selected += 1;
                }
            }
            ids.truncate(plan.selected);
            Ok((ids, Some(plan)))
        })();
        *self.signal.lock().map_err(|_| Error::Cancelled)? = None;
        drop(stmt);
        drop(snapshot);
        check_cancel(&cancel)?;
        work
    }

    /// Check what a manual edit would change, without saving any article state or history.
    ///
    /// # Errors
    /// Unknown articles, invalid tag names, cancellation and SQLite failures are reported.
    pub fn plan_change(&self, ids: &[i64], change: &Change, now: i64) -> Result<ChangePlan> {
        self.plan_change_with_cancel(ids, change, now, Arc::new(AtomicBool::new(false)))
    }

    /// Plan an edit as in [Self::plan_change] with a caller-owned cancellation signal.
    ///
    /// # Errors
    /// Returns [Error::Cancelled] when interrupted, or any other planning error.
    pub fn plan_change_with_cancel(
        &self,
        ids: &[i64],
        change: &Change,
        now: i64,
        cancel: Arc<AtomicBool>,
    ) -> Result<ChangePlan> {
        self.change_in_mode(ids, change, now, cancel, Mode::Plan)
    }

    /// Commit a selection as one reversible manual edit. Repeated IDs are harmless.
    ///
    /// # Errors
    /// Missing IDs, invalid tags or [Error::UndoBudgetExceeded] abort the edit.
    pub fn change(&self, ids: &[i64], change: &Change, now: i64) -> Result<usize> {
        self.change_with_cancel(ids, change, now, Arc::new(AtomicBool::new(false)))
    }

    /// Commit a logged edit, or cancel before the SQLite commit boundary.
    ///
    /// # Errors
    /// Returns [Error::Cancelled] when interrupted, or any other edit error.
    pub fn change_with_cancel(
        &self,
        ids: &[i64],
        change: &Change,
        now: i64,
        cancel: Arc<AtomicBool>,
    ) -> Result<usize> {
        Ok(self
            .change_in_mode(ids, change, now, cancel, Mode::Tracked(MAX_BYTES))?
            .changed)
    }

    /// Apply an explicitly approved edit without creating new undo history.
    /// A nonempty edit clears redo and drops all earlier operations touching changed articles.
    ///
    /// # Errors
    /// Invalid targets or database failures roll back both the edit and history changes.
    pub fn change_untracked(&self, ids: &[i64], change: &Change, now: i64) -> Result<usize> {
        self.change_untracked_with_cancel(ids, change, now, Arc::new(AtomicBool::new(false)))
    }

    /// Apply an explicitly approved untracked edit with a cancellation signal.
    ///
    /// # Errors
    /// Returns [Error::Cancelled] when interrupted, or other errors described by [Self::change_untracked].
    pub fn change_untracked_with_cancel(
        &self,
        ids: &[i64],
        change: &Change,
        now: i64,
        cancel: Arc<AtomicBool>,
    ) -> Result<usize> {
        Ok(self
            .change_in_mode(ids, change, now, cancel, Mode::Untracked)?
            .changed)
    }

    fn change_in_mode(
        &self,
        ids: &[i64],
        change: &Change,
        now: i64,
        cancel: Arc<AtomicBool>,
        mode: Mode,
    ) -> Result<ChangePlan> {
        let run = |tx: &Connection, cancel: &AtomicBool| {
            let selected = stage_selection(tx, ids, cancel)?;
            let plan = if let Some((kind, value)) = field(change) {
                simple(tx, kind, value, now, selected, mode)?
            } else {
                compound(tx, change, now, selected, mode, cancel)?
            };
            tx.execute("DELETE FROM selection", [])?;
            Ok(plan)
        };
        if mode != Mode::Plan || !self.db.is_autocommit() {
            return self.write_with_cancel(cancel, run);
        }

        // SQLite's READONLY open flag prevents writes to the main DB, but
        // query_only also disables TEMP staging. Temporarily lift only that
        // extra guard to pin a read snapshot and stage IDs without a writer lock.
        check_cancel(&cancel)?;
        if self.readonly {
            self.db.pragma_update(None, "query_only", false)?;
        }
        let result = (|| {
            let tx = rusqlite::Transaction::new_unchecked(
                &self.db,
                rusqlite::TransactionBehavior::Deferred,
            )?;
            *self.signal.lock().map_err(|_| Error::Cancelled)? = Some((cancel.clone(), None));
            let work = run(&tx, &cancel);
            *self.signal.lock().map_err(|_| Error::Cancelled)? = None;
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            work
        })();
        if self.readonly {
            self.db.pragma_update(None, "query_only", true)?;
        }
        result
    }

    /// Commit complete rule effects without replaying old score or notification side effects.
    ///
    /// # Errors
    /// Fails atomically for unknown articles or failed writes.
    pub fn apply_effects(
        &self,
        items: &[(i64, Effects)],
        now: i64,
        undoable: bool,
    ) -> Result<usize> {
        self.apply_effects_observed(
            items.iter().map(|(id, effects)| Ok((*id, effects))),
            now,
            undoable,
            Arc::new(AtomicBool::new(false)),
        )
    }

    /// Apply computed rule effects incrementally in a single transaction.
    ///
    /// The iterator may read through this store, but must not write to the
    /// profile or perform external effects. Cancellation or an invalid item
    /// rolls back every change. History is bounded before accumulating a
    /// delta over the budget.
    ///
    /// # Errors
    /// Returns cancellation, invalid effect, Undo budget, or write errors.
    pub fn apply_effects_observed<E: std::borrow::Borrow<Effects>>(
        &self,
        items: impl IntoIterator<Item = Result<(i64, E)>>,
        now: i64,
        undoable: bool,
        cancel: Arc<AtomicBool>,
    ) -> Result<usize> {
        self.write_with_cancel(cancel, |tx, cancel| {
            let op = if undoable {
                Some(begin(tx, "patch")?)
            } else {
                None
            };
            let mut count = 0;
            let mut bytes = 0u64;
            let mut items = items.into_iter();
            loop {
                check_cancel(cancel)?;
                let Some(item) = items.next() else { break };
                let (id, e) = item?;
                let e = e.borrow();
                let before = snapshot(tx, id)?;
                tx.prepare_cached(
                    "UPDATE article_states SET
                read_at=CASE WHEN coalesce(manual_read,?1) THEN coalesce(read_at,?2) ELSE NULL END,
                starred=coalesce(manual_star,?3), read_later=coalesce(manual_later,?4),
                hidden=coalesce(manual_hide,?5),score=?6,matched=?7 WHERE article_id=?8",
                )?
                .execute(params![
                    e.read,
                    now,
                    e.starred,
                    e.read_later,
                    e.hidden,
                    e.score,
                    serde_json::to_string(&e.reasons)?,
                    id
                ])?;
                tx.prepare_cached(
                    "DELETE FROM article_tags WHERE article_id=? AND manual IS NULL",
                )?
                .execute([id])?;
                tx.prepare_cached("UPDATE article_tags SET automatic=0 WHERE article_id=?")?
                    .execute([id])?;
                for tag in &e.tags {
                    let name = normalize(tag);
                    tx.prepare_cached(
                        "INSERT INTO article_tags(article_id,name,automatic) VALUES(?,?,1)
                    ON CONFLICT(article_id,name) DO UPDATE SET automatic=1 WHERE manual IS NULL",
                    )?
                    .execute(params![id, name])?;
                }

                let after = snapshot(tx, id)?;
                if let Some(op) = op {
                    let (before, after) = diff(before, after);
                    if !before.is_empty() {
                        let old = serde_json::to_string(&before)?;
                        let new = serde_json::to_string(&after)?;
                        bytes = bytes.saturating_add(48 + old.len() as u64 + new.len() as u64);
                        enforce_budget(bytes, MAX_BYTES)?;
                        count += insert_patch(tx, op, id, &old, &new)?;
                    }
                } else {
                    count += usize::from(before != after);
                }
            }
            if let Some(op) = op {
                finish(tx, op, count)?;
            }
            Ok(count)
        })
    }

    /// Revert the last applied operation, not any later feed content updates.
    ///
    /// # Errors
    /// A conflicting edit to the same field aborts the undo.
    pub fn undo(&self) -> Result<usize> {
        let tx = self.write()?;
        let n = replay(&tx, false)?;
        tx.commit()?;
        Ok(n)
    }

    /// Replay the next undone operation.
    ///
    /// # Errors
    /// A conflicting edit to the same field aborts the redo.
    pub fn redo(&self) -> Result<usize> {
        let tx = self.write()?;
        let n = replay(&tx, true)?;
        tx.commit()?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Entry, Feed};

    #[test]
    fn stream_rule_application_is_cancelled_atomically_and_preserves_redo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path().join("profile.db"))?;
        let feed = db.add_feed(&Feed {
            url: "https://rules-jobs.invalid/feed".into(),
            ..Feed::default()
        })?;
        let articles = [
            Entry {
                title: "Alpha".into(),
                url: "https://rules-jobs.invalid/a".into(),
                ..Entry::default()
            },
            Entry {
                title: "Beta".into(),
                url: "https://rules-jobs.invalid/b".into(),
                ..Entry::default()
            },
        ];
        let ids = db.ingest(feed, &articles, 10)?.new;
        db.change(&ids[..1], &Change::Star(true), 20)?;
        assert_eq!(db.undo()?, 1);
        let stop = Arc::new(AtomicBool::new(false));
        let staged = ids.iter().enumerate().map(|(index, &id)| {
            if index > 0 {
                stop.store(true, Ordering::Release);
            }
            Ok((
                id,
                Effects {
                    read: true,
                    score: 4,
                    ..Effects::default()
                },
            ))
        });
        assert!(matches!(
            db.apply_effects_observed(staged, 30, true, stop.clone()),
            Err(Error::Cancelled)
        ));
        assert_eq!(db.unread()?, 2);
        assert_eq!(db.redo()?, 1);
        db.check()?;
        Ok(())
    }

    #[test]
    fn budget_preflight_and_overflow_do_not_mutate_or_clear_redo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path().join("undo.db"))?;
        let feed = db.add_feed(&Feed {
            url: "https://undo.invalid/rss".into(),
            ..Default::default()
        })?;
        let ids = db
            .ingest(
                feed,
                &["first", "second"].map(|title| Entry {
                    external_id: Some(title.into()),
                    title: title.into(),
                    ..Default::default()
                }),
                1,
            )?
            .new;
        db.change(&ids, &Change::Star(true), 1)?;
        db.undo()?;
        for change in [Change::Read(true), Change::AddTag("日本語".into())] {
            let plan = db.plan_change(&ids, &change, 2)?;
            assert_eq!(plan.changed, 2);
            let naive = (plan.undo_bytes / 2) + 1;
            let err = db
                .change_in_mode(
                    &ids,
                    &change,
                    2,
                    Arc::new(AtomicBool::new(false)),
                    Mode::Tracked(naive),
                )
                .unwrap_err();
            assert!(matches!(err,Error::UndoBudgetExceeded{required,limit}
                if required==plan.undo_bytes && limit==naive));
            assert!(db.article(ids[0])?.read_at.is_none());
            assert!(db.article(ids[0])?.tags.is_empty());
        }
        assert_eq!(db.redo()?, 2);
        assert!(db.article(ids[0])?.starred);
        // Deliberately untracked writes invalidate older operations on the same
        // articles, but must not alter the state those operations already produced.
        assert_eq!(
            db.change_untracked(&ids[..1], &Change::AddTag("done".into()), 3)?,
            1
        );
        assert!(db.article(ids[0])?.starred);
        assert!(db.article(ids[1])?.starred);
        assert_eq!(db.undo()?, 0);
        Ok(())
    }
}
