//! Print an illustrative capture from the production renderer, using synthetic data.
use perch_tui::{Article, Options, Page, Row, Source, snapshot};
fn main() -> std::io::Result<()> {
    let times = 1797381120000;
    let titles = [
        ("Rust Blog", "Announcing Rust 2024"),
        ("気まぐれ開発記", "非同期処理で画面を止めないために"),
        ("Terminal Notes", "Document layout in a narrow terminal"),
        ("Readers", "日本語検索と全角記号の扱い"),
        ("日々の散歩", "京都の川沿いを歩く"),
        ("Rust Blog", "What’s new in Clippy?"),
        ("Terminal Notes", "Rendering emoji sequences 👩‍💻"),
        ("日々の散歩", "朝の読書とコーヒー"),
        ("Readers", "The art of short summaries"),
        ("Readers", "Combining characters: café"),
    ];
    let rows = titles
        .iter()
        .enumerate()
        .map(|(i, (feed, title))| Row {
            id: i as i64 + 1,
            title: title.to_string(),
            feed: feed.to_string(),
            fetched: times - i as i64 * 900000,
            starred: i == 0 || i == 3,
            unconfirmed: i == 2,
            read_later: i == 7,
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let sources = [
        "Rust Blog",
        "気まぐれ開発記",
        "Terminal Notes",
        "Readers",
        "日々の散歩",
    ]
    .iter()
    .enumerate()
    .map(|(i, src)| Source {
        feed: Some(i as i64 + 1),
        title: src.to_string(),
        unread: titles.iter().filter(|(name, _)| name == src).count(),
        pinned: i == 0,
        path: if i == 0 {
            vec![]
        } else if i < 3 {
            vec!["Technology".into()]
        } else {
            vec!["Reading".into()]
        },
        ..Default::default()
    })
    .collect();
    let article=Article{row:rows[0].clone(),body:"<h2>The new edition</h2><p>Rust 2024 is now available. Projects can migrate at their own pace, one crate at a time.</p><h3>Try it locally</h3><pre><code class='language-shell'>cargo fix --edition\ncargo test --doc</code></pre><p>Read the <a href='https://doc.rust-lang.org/edition-guide/'>Edition Guide</a> for details.</p><blockquote>Change the edition only after reviewing your migration.</blockquote>".into(),html:true,author:"Editorial team".into(),..Default::default()};
    let options = Options {
        config: serde_json::json!({"ui":{"datetime":{"timezone":"Asia/Tokyo"}}}),
        ..Default::default()
    };
    let page = Page {
        sources,
        unread: rows.len(),
        total: Some(rows.len()),
        rows,
        last_refresh: Some(times + 8 * 60000),
        ..Default::default()
    };
    let mut args = std::env::args().skip(1);
    let w = args.next().and_then(|a| a.parse().ok()).unwrap_or(160);
    let h = args.next().and_then(|a| a.parse().ok()).unwrap_or(45);
    print!("{}", snapshot(page, Some(article), options, w, h)?);
    Ok(())
}
