//! Compare a new rank index with an existing generated profile without changing it.
//! Only use the benchmark fixture. The source is always opened read-only.
use perch_storage::{SearchOptions, Store};
use rusqlite::{Connection, OpenFlags};
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let original = std::env::args().nth(1).ok_or("Missing benchmark file")?;
    let temp = tempfile::Builder::new()
        .prefix("perch-index-")
        .tempdir_in("target")?;
    let path = temp.path().join("copy.db");
    let input = Connection::open_with_flags(&original, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    input.backup("main", &path, None::<fn(rusqlite::backup::Progress)>)?;
    drop(input);
    println!("Staged {} bytes", path.metadata()?.len());
    let db = Store::open(&path)?;
    println!("{:?}", db.stats()?);
    let raw = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = raw.prepare("EXPLAIN QUERY PLAN SELECT a.id,e.id FROM article_states s INDEXED BY by_score CROSS JOIN articles a ON a.id=s.article_id CROSS JOIN feed_entries e ON e.id=a.representative CROSS JOIN feeds f ON f.id=e.feed_id WHERE s.hidden=0 AND f.archived=0 ORDER BY s.score DESC,s.article_id DESC LIMIT 50")?;
    for row in stmt.query_map([], |r| r.get::<_, String>(3))? {
        println!("{}", row?);
    }
    let mut times = Vec::new();
    let q = SearchOptions {
        sort: "score".into(),
        limit: Some(50),
        ..Default::default()
    };
    let expected = db.list(&q)?;
    for _ in 0..20 {
        let t = Instant::now();
        assert_eq!(db.list(&q)?, expected);
        times.push(t.elapsed().as_secs_f64() * 1000.);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "score: count={} {:.3}/{:.3}/{:.3} ms",
        expected.len(),
        times[9],
        times[18],
        times[19]
    );
    Ok(())
}
