//! Derived, non-authoritative presentation keys. Always update alongside source rows.
use crate::{Error, Result, Scalar};
use perch_core::normalize;
use rusqlite::{Connection, functions::FunctionFlags, params};

pub(crate) fn register(db: &Connection) -> Result<()> {
    db.create_scalar_function(
        "perch_sort",
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_DIRECTONLY,
        |ctx| Ok(normalize(&ctx.get::<String>(0)?)),
    )?;
    Ok(())
}

pub(crate) fn fill(db: &Connection) -> Result<()> {
    db.execute_batch(
        "UPDATE articles AS a SET (title_key,feed_key)=(
        SELECT perch_sort(e.title),perch_sort(f.title) FROM feed_entries e
        JOIN feeds f ON f.id=e.feed_id WHERE e.id=a.representative
    );",
    )?;
    Ok(())
}

pub(crate) fn refresh(db: &Connection, id: i64) -> Result<()> {
    db.prepare_cached(
        "UPDATE articles AS a SET (title_key,feed_key)=(
        SELECT perch_sort(e.title),perch_sort(f.title) FROM feed_entries e
        JOIN feeds f ON f.id=e.feed_id WHERE e.id=a.representative
    ) WHERE a.id=?",
    )?
    .execute([id])?;
    Ok(())
}

pub(crate) fn renamed_feed(db: &Connection, id: i64, old: &str, new: &str) -> Result<()> {
    if old == new {
        return Ok(());
    }
    let key = normalize(new);
    if normalize(old) == key {
        return Ok(());
    }
    // Uses representative_lookup plus the feed_id prefix of source_articles.
    db.prepare_cached(
        "UPDATE articles SET feed_key=?1 WHERE feed_key IS NOT ?1
        AND representative IN (SELECT id FROM feed_entries WHERE feed_id=?2)",
    )?
    .execute(params![key, id])?;
    Ok(())
}

pub(crate) fn check(db: &Connection) -> Result<()> {
    let invalid = db.scalar::<bool, _>(
        "SELECT EXISTS(
        SELECT 1 FROM articles a
        JOIN feed_entries e ON e.id=a.representative
        JOIN feeds f ON f.id=e.feed_id
        WHERE a.title_key IS NOT perch_sort(e.title) OR a.feed_key IS NOT perch_sort(f.title)
    )",
        [],
    )?;
    if invalid {
        return Err(Error::Invalid("Representative sort keys are inconsistent"));
    }
    if db.scalar::<bool, _>(
        "SELECT EXISTS(
            SELECT 1 FROM feeds archived
            CROSS JOIN feed_entries old ON old.feed_id=archived.id
            CROSS JOIN articles a ON a.representative=old.id
            WHERE archived.archived=1 AND EXISTS (
                SELECT 1 FROM feed_entries live JOIN feeds f ON f.id=live.feed_id
                WHERE live.article_id=a.id AND f.archived=0)
        )",
        [],
    )? {
        return Err(Error::Invalid(
            "An archived representative shadows a live delivery",
        ));
    }
    Ok(())
}
