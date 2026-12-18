use crate::Scalar;
use crate::{Error, Feed, FetchRecord, Notification, Result, Store, ingest};
use perch_core::{normalize, subscription_url};
use rusqlite::{Connection, OptionalExtension, Row, params};
use url::Url;

const FEED_SELECT:&str="SELECT f.id,f.url,f.title,ifnull(p.path,''),f.auth,f.paused,f.archived,f.pinned,f.etag,f.last_modified,
    f.next_fetch,f.last_fetch,f.failures,f.settings,f.tags FROM feeds f LEFT JOIN folder_paths p ON p.id=f.folder_id";
fn to_feed(r: &Row<'_>) -> rusqlite::Result<Feed> {
    Ok(Feed {
        id: r.get(0)?,
        url: r.get(1)?,
        title: r.get(2)?,
        folder: r.get(3)?,
        auth: r.get(4)?,
        paused: r.get(5)?,
        archived: r.get(6)?,
        pinned: r.get(7)?,
        etag: r.get(8)?,
        last_modified: r.get(9)?,
        next_fetch: r.get(10)?,
        last_fetch: r.get(11)?,
        failures: r.get(12)?,
        settings: r.get(13)?,
        tags: super::query::json(r, 14)?,
    })
}
fn part(s: &str) -> Result<&str> {
    let s = s.trim();
    if s.is_empty() || matches!(s, "." | "..") || s.contains(char::is_control) {
        return Err(Error::Invalid("Invalid folder name"));
    }
    Ok(s)
}
fn folder(db: &Connection, path: &str, create: bool) -> Result<Option<i64>> {
    if path.is_empty() {
        return Ok(None);
    }
    let mut parent = None;
    for name in path.split('/') {
        let name = part(name)?;
        let norm = normalize(name);
        let found = db
            .query_row(
                "SELECT id FROM folders WHERE ifnull(parent_id,0)=ifnull(?1,0) AND norm=?2",
                params![parent, norm],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() && create {
            db.execute(
                "INSERT INTO folders(parent_id,name,norm) VALUES(?1,?2,?3)",
                params![parent, name, norm],
            )?;
            parent = Some(db.last_insert_rowid());
        } else {
            parent = Some(found.ok_or(Error::Invalid("Unknown folder"))?);
        }
    }
    Ok(parent)
}
fn existing(db: &Connection, path: &str) -> Result<i64> {
    folder(db, path, false)?.ok_or(Error::Invalid("A named folder is required"))
}

pub(crate) fn sensitive(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| {
        !u.username().is_empty()
            || u.password().is_some()
            || u.query_pairs().any(|(key, _)| {
                matches!(
                    key.to_ascii_lowercase().as_str(),
                    "token"
                        | "auth"
                        | "access_token"
                        | "key"
                        | "api_key"
                        | "apikey"
                        | "password"
                        | "signature"
                        | "sig"
                        | "secret"
                        | "auth_token"
                        | "refresh_token"
                        | "x-amz-signature"
                        | "x-amz-credential"
                        | "x-amz-security-token"
                        | "session"
                        | "sessionid"
                        | "session_id"
                        | "accesskey"
                        | "authkey"
                        | "passkey"
                        | "oauth_token"
                        | "private_token"
                        | "client_secret"
                        | "jwt"
                )
            })
    })
}

fn refresh_representatives(db: &Connection, feed_id: i64) -> Result<()> {
    let mut affected =
        db.prepare("SELECT DISTINCT article_id FROM feed_entries WHERE feed_id=?")?;
    for article in affected.query_map([feed_id], |r| r.get::<_, i64>(0))? {
        ingest::represent(db, article?)?;
    }
    Ok(())
}

fn persist(db: &Connection, f: &Feed, insert: bool, explicit_folder: bool) -> Result<i64> {
    let url = subscription_url(&f.url).ok_or(Error::Invalid(
        "A valid, credential-free HTTP(S) address is required",
    ))?;
    if sensitive(&url) || super::backup::has_secret(&f.settings) {
        return Err(Error::Invalid(
            "Store credentials as external references, never inline",
        ));
    }
    let tags = serde_json::to_string(&f.tags)?;
    if insert
        && let Some((id, archived)) = db
            .query_row(
                "SELECT id,archived FROM feeds WHERE url=?1 AND auth IS ?2",
                params![url, f.auth],
                |r| Ok((r.get(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?
    {
        if archived {
            if explicit_folder || !f.folder.is_empty() {
                let parent = folder(db, &f.folder, true)?;
                db.execute(
                    "UPDATE feeds SET folder_id=? WHERE id=?",
                    params![parent, id],
                )?;
                prune_folders(db)?;
            }
            db.execute(
                "UPDATE feeds SET archived=0,paused=0,next_fetch=0 WHERE id=?1",
                [id],
            )?;
            refresh_representatives(db, id)?;
        }
        return Ok(id);
    }
    let parent = folder(db, &f.folder, true)?;
    let title = if f.title.is_empty() { &url } else { &f.title };
    let values = params![
        url,
        title,
        parent,
        f.auth,
        f.paused,
        f.archived,
        f.pinned,
        f.etag,
        f.last_modified,
        f.next_fetch,
        f.last_fetch,
        f.failures,
        serde_json::to_string(&f.settings)?,
        tags,
        f.id
    ];
    if insert {
        db.execute("INSERT INTO feeds(url,title,folder_id,auth,paused,archived,pinned,etag,last_modified,next_fetch,last_fetch,failures,settings,tags)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",&values[..14])?;
        Ok(db.last_insert_rowid())
    } else {
        let former: String = db.scalar("SELECT title FROM feeds WHERE id=?", [f.id])?;
        if db.execute("UPDATE feeds SET url=?,title=?,folder_id=?,auth=?,paused=?,archived=?,pinned=?,etag=?,last_modified=?,next_fetch=?,last_fetch=?,failures=?,settings=?,tags=? WHERE id=?",values)?!=1{
            return Err(Error::Invalid("Unknown feed"));
        }
        crate::order_keys::renamed_feed(db, f.id, &former, title)?;
        Ok(f.id)
    }
}

// Archived subscriptions retain their placement for later resubscription.
pub(super) fn prune_folders(db: &Connection) -> Result<()> {
    // RESTRICT is immediate, so remove children before their parents.
    while db.execute("DELETE FROM folders WHERE NOT EXISTS (SELECT 1 FROM feeds WHERE folder_id=folders.id) AND NOT EXISTS (SELECT 1 FROM folders child WHERE child.parent_id=folders.id)",[])? !=0 {}
    Ok(())
}

impl Store {
    /// List paths with a live subscription in the subtree, including paused feeds.
    ///
    /// # Errors
    /// Returns database read errors.
    pub fn folders(&self) -> Result<Vec<String>> {
        Ok(self
            .folder_counts()?
            .into_iter()
            .map(|(p, _, _)| p)
            .collect())
    }
    /// Return visible paths and direct subscription and child counts, including archived contents.
    ///
    /// # Errors
    /// Returns database read errors.
    pub fn folder_counts(&self) -> Result<Vec<(String, i64, i64)>> {
        Ok(self
            .db
            .prepare("WITH RECURSIVE visible(id) AS (
SELECT folder_id FROM feeds WHERE archived=0 AND folder_id IS NOT NULL
UNION SELECT parent_id FROM folders JOIN visible ON folders.id=visible.id WHERE parent_id IS NOT NULL
) SELECT path,(SELECT count(*) FROM feeds WHERE folder_id=visible.id),(SELECT count(*) FROM folders WHERE parent_id=visible.id) FROM folder_paths JOIN visible USING(id) ORDER BY path")?
            .query_map([], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Move or rename a subtree; cycles and normalized duplicates are rejected.
    ///
    /// # Errors
    /// Returns an error for invalid paths or conflicting names.
    pub fn rename_folder(&self, path: &str, new_path: &str) -> Result<()> {
        let tx = self.write()?;
        let id = existing(&tx, path)?;
        let (base, name) = new_path.rsplit_once('/').unwrap_or(("", new_path));
        let name = part(name)?;
        let parent = folder(&tx, base, true)?;
        tx.execute(
            "UPDATE folders SET parent_id=?1,name=?2,norm=?3 WHERE id=?4",
            params![parent, name, normalize(name), id],
        )?;
        prune_folders(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Reparent children and subscriptions, optionally moving feeds to Unfiled.
    ///
    /// # Errors
    /// Fails atomically on name conflicts or a missing folder.
    pub fn remove_folder(&self, path: &str, unfile: bool) -> Result<()> {
        let tx = self.write()?;
        let id = existing(&tx, path)?;
        let parent: Option<i64> = tx.scalar("SELECT parent_id FROM folders WHERE id=?", [id])?;
        if tx.prepare("SELECT 1 FROM folders child JOIN folders sibling ON sibling.norm=child.norm AND sibling.parent_id IS ?2 WHERE child.parent_id=?1 AND sibling.id<>?1")?.exists(params![id,parent])?{
            return Err(Error::Invalid("Folder name conflict, possibly in an archived branch. Rename the conflicting child with 'feed folder rename' first."));
        }
        // Vacate the unique sibling slot before reparenting so a child sharing
        // the deleted folder's own name (e.g. A/A -> A) does not collide with it.
        tx.execute("UPDATE folders SET norm=char(1)||id WHERE id=?", [id])?;
        tx.execute(
            "UPDATE folders SET parent_id=? WHERE parent_id=?",
            params![parent, id],
        )?;
        tx.execute(
            "UPDATE feeds SET folder_id=? WHERE folder_id=?",
            params![if unfile { None } else { parent }, id],
        )?;
        tx.execute("DELETE FROM folders WHERE id=?", [id])?;
        prune_folders(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Get all subscriptions, including paused and archived ones.
    ///
    /// # Errors
    /// Returns database or deserialization errors.
    pub fn feeds(&self) -> Result<Vec<Feed>> {
        Ok(self
            .db
            .prepare(&format!(
                "{FEED_SELECT} ORDER BY f.pinned DESC,p.path,f.title,f.id"
            ))?
            .query_map([], to_feed)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Load only authenticated subscriptions for retention reconciliation.
    ///
    /// # Errors
    /// Returns database or deserialization errors.
    pub fn authenticated_feeds(&self) -> Result<Vec<Feed>> {
        Ok(self
            .db
            .prepare(&format!("{FEED_SELECT} WHERE f.auth IS NOT NULL"))?
            .query_map([], to_feed)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Reconcile projected scheduling fields in one transaction. The callback
    /// receives only the ID, paused/archived flags, timing and failure fields,
    /// and JSON settings; all unrelated fields are intentionally left default.
    /// Return a changed deadline, its reason, and an optional legacy floor.
    ///
    /// # Errors
    /// Returns database, write or commit errors. An unsuccessful write leaves
    /// all schedules in this operation unchanged.
    pub fn reconcile_schedules(
        &self,
        mut decide: impl FnMut(Feed) -> Option<(i64, String, Option<i64>)>,
    ) -> Result<()> {
        let tx = self.write()?;
        let rows = tx
            .prepare(
                "SELECT id,paused,archived,next_fetch,last_fetch,failures,settings FROM feeds",
            )?
            .query_map([], |row| {
                Ok(Feed {
                    id: row.get(0)?,
                    paused: row.get(1)?,
                    archived: row.get(2)?,
                    next_fetch: row.get(3)?,
                    last_fetch: row.get(4)?,
                    failures: row.get(5)?,
                    settings: row.get(6)?,
                    ..Feed::default()
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        {
            let mut update = tx.prepare(
                "UPDATE feeds SET next_fetch=?2,settings=CASE WHEN ?4 IS NULL THEN
                  json_set(CASE WHEN json_type(settings)='object' THEN settings ELSE '{}' END,
                    '$.schedule_reason',?3)
                  ELSE json_set(CASE WHEN json_type(settings)='object' THEN settings ELSE '{}' END,
                    '$.schedule_reason',?3,'$.legacy_safe_until',?4) END WHERE id=?1",
            )?;
            for row in rows {
                let id = row.id;
                if let Some((deadline, reason, legacy)) = decide(row) {
                    update.execute(params![id, deadline, reason, legacy])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Load a subscription by persistent ID.
    ///
    /// # Errors
    /// Fails if no such subscription exists.
    pub fn feed(&self, id: i64) -> Result<Feed> {
        Ok(self
            .db
            .query_row(&format!("{FEED_SELECT} WHERE f.id=?"), [id], to_feed)?)
    }

    /// Insert or reactivate a subscription; preserve existing data on duplicates.
    ///
    /// # Errors
    /// Returns validation and database errors.
    pub fn add_feed(&self, feed: &Feed) -> Result<i64> {
        let tx = self.write()?;
        let id = persist(&tx, feed, true, false)?;
        tx.commit()?;
        Ok(id)
    }

    /// Add a subscription with an explicit placement, including the root.
    /// Existing live subscriptions keep their original placement.
    ///
    /// # Errors
    /// Returns validation or transaction errors without committing folder changes.
    pub fn add_feed_at(&self, feed: &Feed) -> Result<i64> {
        let tx = self.write()?;
        let id = persist(&tx, feed, true, true)?;
        tx.commit()?;
        Ok(id)
    }

    /// Authentication IDs whose feeds may contain previously persisted bodies.
    /// This reads feed metadata only; callers can withhold an obsolete profile
    /// view when a read-only connection cannot apply a stricter policy.
    ///
    /// # Errors
    /// Returns a metadata query error if policy safety cannot be inferred.
    pub fn retained_auth_profiles(&self) -> Result<Vec<String>> {
        Ok(self.db.prepare("SELECT DISTINCT auth FROM feeds WHERE auth IS NOT NULL AND json_extract(settings,'$.persist_content')=1")?
            .query_map([],|row|row.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Change a subscription and purge restricted cached content if required.
    ///
    /// # Errors
    /// Fails atomically on invalid values or duplicate identities.
    pub fn save_feed(&self, feed: &Feed) -> Result<()> {
        let tx = self.write()?;
        let old = self.feed(feed.id)?;
        persist(&tx, feed, false, false)?;
        if old.folder != feed.folder {
            prune_folders(&tx)?;
        }
        if ingest::persists(&old) && !ingest::persists(feed) {
            ingest::restrict(&tx, feed.id)?;
        }
        if old.archived != feed.archived || old.settings["priority"] != feed.settings["priority"] {
            refresh_representatives(&tx, feed.id)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Archive a subscription or remove only its deliveries when permanent is true.
    ///
    /// # Errors
    /// Fails on missing feeds or write errors.
    pub fn remove_feed(&self, id: i64, permanent: bool) -> Result<()> {
        if !permanent {
            let mut f = self.feed(id)?;
            f.archived = true;
            return self.save_feed(&f);
        }
        let tx = self.write()?;
        let affected = tx
            .prepare("SELECT DISTINCT article_id FROM feed_entries WHERE feed_id=?")?
            .query_map([id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        if tx.execute("DELETE FROM feeds WHERE id=?", [id])? != 1 {
            return Err(Error::Invalid("Unknown feed"));
        }
        prune_folders(&tx)?;
        for article in affected {
            ingest::represent(&tx, article)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Commit scheduling, validators and a sanitized outcome, retaining fifty attempts.
    ///
    /// # Errors
    /// Fails atomically on invalid feed or write failure.
    pub fn record_fetch(&self, feed: &Feed, r: &FetchRecord) -> Result<()> {
        let tx = self.write()?;
        let mut current = self.feed(feed.id)?;
        if current.url != feed.url || current.auth != feed.auth {
            return Err(Error::Conflict);
        }
        current.etag = feed.etag.clone();
        current.last_modified = feed.last_modified.clone();
        current.next_fetch = feed.next_fetch;
        current.last_fetch = feed.last_fetch;
        current.failures = feed.failures;
        current.paused |= feed.paused;
        if let Some(retry) = feed.settings.get("retry_not_before") {
            if !current.settings.is_object() {
                current.settings = serde_json::json!({});
            }
            current.settings["retry_not_before"] = retry.clone();
        } else if let Some(settings) = current.settings.as_object_mut() {
            settings.remove("retry_not_before");
        }
        if current.title == current.url && !feed.title.is_empty() {
            current.title = feed.title.clone();
        }
        persist(&tx, &current, false, false)?;
        tx.execute("INSERT INTO fetch_history(feed_id,at,status,elapsed_ms,bytes,added,updated,reason) VALUES(?,?,?,?,?,?,?,?)",params![feed.id,r.at,r.status,r.elapsed_ms,r.bytes,r.added,r.updated,r.reason])?;
        tx.execute("DELETE FROM fetch_history WHERE feed_id=?1 AND id IN(SELECT id FROM fetch_history WHERE feed_id=?1 ORDER BY id DESC LIMIT -1 OFFSET 50)",[feed.id])?;
        tx.commit()?;
        Ok(())
    }

    /// Report most recent attempts first.
    ///
    /// # Errors
    /// Returns database read errors.
    pub fn history(&self, id: i64) -> Result<Vec<FetchRecord>> {
        Ok(self.db.prepare("SELECT at,status,elapsed_ms,bytes,added,updated,reason FROM fetch_history WHERE feed_id=? ORDER BY id DESC")?.query_map([id],|r|Ok(FetchRecord{
            at:r.get(0)?,status:r.get(1)?,elapsed_ms:r.get(2)?,bytes:r.get(3)?,added:r.get(4)?,updated:r.get(5)?,reason:r.get(6)?
        }))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Save a delivery result; prune events older than thirty days.
    ///
    /// # Errors
    /// Returns database errors including missing articles.
    pub fn record_notification(&self, r: &Notification) -> Result<()> {
        let tx = self.write()?;
        tx.execute(
            "INSERT INTO notification_history(at,article_id,reason,result) VALUES(?,?,?,?)",
            params![r.at, r.article_id, r.reason, r.result],
        )?;
        tx.execute(
            "DELETE FROM notification_history WHERE at<?",
            [r.at.saturating_sub(30 * 86400000)],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Read the notification log with most recent events first.
    ///
    /// # Errors
    /// Returns database read errors.
    pub fn notifications(&self) -> Result<Vec<Notification>> {
        Ok(self.db.prepare("SELECT at,article_id,reason,result FROM notification_history ORDER BY at DESC,id DESC")?.query_map([],|r|Ok(Notification{
            at:r.get(0)?,article_id:r.get(1)?,reason:r.get(2)?,result:r.get(3)?
        }))?.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod schedule_projection_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schedule_projection_only_changes_permitted_fields_and_skips_clean_rows() {
        let temp = tempfile::tempdir().unwrap();
        let db = Store::open(temp.path().join("perch.db")).unwrap();
        let first = db
            .add_feed(&Feed {
                url: "https://fixture.invalid/first".into(),
                title: "first".into(),
                folder: "Fixtures/Nested".into(),
                auth: Some("fixture".into()),
                etag: Some("untouched".into()),
                tags: vec!["pin".into()],
                settings: json!({"priority": 2, "persist_content": true, "retry_not_before":42}),
                ..Feed::default()
            })
            .unwrap();
        let second = db
            .add_feed(&Feed {
                url: "https://fixture.invalid/second".into(),
                title: "second".into(),
                ..Feed::default()
            })
            .unwrap();
        db.db
            .execute_batch(
                "CREATE TEMP TABLE schedule_changes(id INT);
             CREATE TEMP TRIGGER schedule_watch AFTER UPDATE ON feeds
             BEGIN INSERT INTO schedule_changes VALUES (new.id); END;",
            )
            .unwrap();
        let before = db.feed(first).unwrap();
        let untouched = db.feed(second).unwrap();
        assert_eq!(db.authenticated_feeds().unwrap(), vec![before.clone()]);
        db.reconcile_schedules(|feed| {
            assert!(feed.url.is_empty() && feed.folder.is_empty());
            (feed.id == first).then(|| (51, "projected".into(), Some(47)))
        })
        .unwrap();
        let mut expected = before;
        expected.next_fetch = 51;
        expected.settings["schedule_reason"] = json!("projected");
        expected.settings["legacy_safe_until"] = json!(47);
        assert_eq!(db.feed(first).unwrap(), expected);
        assert_eq!(db.feed(second).unwrap(), untouched);
        db.reconcile_schedules(|_| None).unwrap();
        let updates = db
            .db
            .prepare("SELECT id FROM schedule_changes")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<i64>>>()
            .unwrap();
        assert_eq!(updates, vec![first]);
    }
}
