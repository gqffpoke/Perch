//! Warm read-only latency and integrity probe for a generated benchmark profile.
//! Pass the profile example's temporary benchmark.db, not a personal profile.
use perch_storage::{SearchOptions, Store};
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("Missing benchmark file")?;
    let db = Store::reader(&path)?;
    let s = db.stats()?;
    println!(
        "sample rows={} entries={} unread={}",
        s.articles, s.entries, s.unread
    );
    let query = SearchOptions {
        unread: true,
        limit: Some(50),
        ..Default::default()
    };
    for label in [
        "page",
        "count",
        "feed",
        "star",
        "tag",
        "title",
        "body",
        "composite",
        "sidebar",
        "score",
        "updated",
        "preview",
    ] {
        let mut times = Vec::new();
        let mut count = 0;
        for k in 0..21 {
            let start = Instant::now();
            let q = |expr: &str| {
                db.list(&SearchOptions {
                    search: expr.to_owned(),
                    unread: false,
                    ..query.clone()
                })
            };
            count = match label {
                "page" => db.list(&query)?.len(),
                "count" => db.unread()? as usize,
                "feed" => db
                    .list(&SearchOptions {
                        feed_id: Some(1),
                        unread: false,
                        ..query.clone()
                    })?
                    .len(),
                "star" => q("is:starred")?.len(),
                "sidebar" => db.unread_counts()?.total as usize,
                "preview" => db.article(1)?.entry.body.len(),
                "score" | "updated" => db
                    .list(&SearchOptions {
                        sort: label.to_owned(),
                        unread: false,
                        ..query.clone()
                    })?
                    .len(),
                "tag" => q("tag:unassigned")?.len(),
                "title" => q("title:惑星")?.len(),
                "body" => q("body:銀河宇宙")?.len(),
                _ => q("title:惑星 body:銀河")?.len(),
            };
            if k > 0 {
                times.push(start.elapsed().as_secs_f64() * 1000.0);
            }
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{label}: count={count} {:.3}/{:.3}/{:.3}ms",
            times[9], times[18], times[19]
        );
    }
    Ok(())
}
