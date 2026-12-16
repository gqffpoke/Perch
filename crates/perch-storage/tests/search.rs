use perch_core::normalize;
use perch_storage::{Change, Entry, Feed, Result, SearchOptions, Store};
use std::sync::{Arc, atomic::AtomicBool};
use tempfile::tempdir;

fn page(q: &str) -> SearchOptions {
    SearchOptions {
        search: q.to_owned(),
        ..Default::default()
    }
}

#[test]
fn independent_oracle_across_scripts_punctuation_and_updates() -> Result<()> {
    let d = tempdir()?;
    let db = Store::open(d.path().join("data.db"))?;
    let id = db.add_feed(&Feed {
        url: "https://example.test/news".into(),
        ..Default::default()
    })?;
    let mut all = Vec::new();
    for i in 0..160 {
        let text = [
            "unicode Ⅰ ① Ｃ＃",
            "東京と大阪 ｶﾞ ｶﾀｶﾅ さくら🌸",
            "2026 .ＮＥＴ 漢字用語",
            "Welcome e\u{301}clair ångström",
            "&&\"\" 😀 ‘quotes’ 雨",
            "入門 Rust DEEP\tWORK",
            "nothing-else",
            "検索 置換 HTML",
        ][i % 8];
        let e = Entry {
            title: format!("#{}", i),
            body: text.into(),
            external_id: Some(i.to_string()),
            ..Default::default()
        };
        all.push(e);
    }
    db.ingest(id, &all, 0)?;
    for round in 0..3 {
        if round == 1 {
            for e in all.iter_mut().step_by(11) {
                e.body = "updated .Net ﾊﾟ".into();
            }
            db.ingest(id, &all, 1)?;
        }
        if round == 2 {
            db.rebuild_search()?;
        }
        for term in [
            "1",
            "C#",
            "カタカナ",
            "ガ",
            "🌸",
            "東京",
            "と大阪",
            ".NET",
            "漢字用語",
            "é",
            "å",
            "&&\"",
            "😀",
            "さ",
            "入門",
            "rust",
            "nothing-else",
            "検索",
            "置換",
            "absent",
            "パ",
            "🌸🌓",
        ] {
            let query = format!("body:\"{}\"", term.replace('"', "\\\""));
            let hits = db.list(&page(&query))?;
            let want = normalize(term);
            let oracle: Vec<_> = all
                .iter()
                .enumerate()
                .rev()
                .filter_map(|(n, e)| normalize(&e.body).contains(&want).then_some(n as i64 + 1))
                .collect();
            assert_eq!(
                hits.iter().map(|a| a.id).collect::<Vec<_>>(),
                oracle,
                "{query}"
            );
        }
    }
    db.check()
}

#[test]
fn compound_hints_respect_or_not_tags_keyset_and_timezone() -> Result<()> {
    let d = tempdir()?;
    let db = Store::open(d.path().join("flow.db"))?;
    let f = db.add_feed(&Feed {
        url: "https://example.test/feed".into(),
        ..Default::default()
    })?;
    let ids = db
        .ingest(
            f,
            &["Rust tips", "Python tips", "Go", "C sharp", "SQLite"].map(|t| Entry {
                title: t.into(),
                external_id: Some(t.into()),
                ..Default::default()
            }),
            0,
        )?
        .new;
    db.change(&[ids[0]], &Change::AddTag("Ｔｅｃｈ".into()), 1)?;
    db.change(&[ids[2]], &Change::Star(true), 2)?;
    assert_eq!(
        db.list(&page("(tag:tech OR is:starred OR Python) NOT SQLite"))?
            .len(),
        3
    );
    assert_eq!(db.list(&page("tag:tech is:unread"))?.len(), 1);
    assert_eq!(db.list(&page("is:starred"))?.len(), 1);
    let mut opts = page("fetched:today");
    opts.timezone = "UTC".into();
    opts.now = 16 * 3600 * 1000;
    assert_eq!(db.list(&opts)?.len(), 5);
    opts.timezone = "Asia/Tokyo".into();
    assert!(db.list(&opts)?.is_empty());
    let mut options = SearchOptions {
        limit: Some(3),
        ..Default::default()
    };
    let hits = db.list(&options)?;
    assert_eq!(hits.len(), 3);
    options.before = Some((hits[2].fetched, hits[2].id));
    let remaining = db.list(&options)?;
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0].id, ids[1]);
    let ordered = db.articles_by_id(&[3, 1, 6, 3])?;
    assert_eq!(ordered.iter().map(|a| a.id).collect::<Vec<_>>(), [3, 1, 3]);
    let signal = Arc::new(AtomicBool::new(true));
    assert!(matches!(
        db.list_with_cancel(&page("Rust"), signal),
        Err(perch_storage::Error::Cancelled)
    ));
    assert_eq!(db.list(&page("Rust"))?.len(), 1);
    db.change(&[ids[3]], &Change::HideRead, 4)?;
    let a = db.article(ids[3])?;
    assert!(a.hidden && a.read_at == Some(4));
    db.undo()?;
    let a = db.article(ids[3])?;
    assert!(!a.hidden && a.read_at.is_none());
    Ok(())
}

#[test]
fn keyset_orders_are_stable_for_ties_and_missing_values() -> Result<()> {
    let tmp = tempdir()?;
    let db = Store::open(tmp.path().join("sort.db"))?;
    let f = db.add_feed(&Feed {
        url: "https://sort.invalid/a".into(),
        title: "lower".into(),
        ..Default::default()
    })?;
    let g = db.add_feed(&Feed {
        url: "https://sort.invalid/b".into(),
        title: "FIRST".into(),
        ..Default::default()
    })?;
    for (i, (title, published, score, feed)) in [
        ("Ａ", Some(10), 2, f),
        ("z", None, 4, f),
        ("a", Some(10), -2, g),
        ("α", Some(20), 2, g),
        ("b", None, 4, f),
        ("q", Some(-1), 2, g),
    ]
    .into_iter()
    .enumerate()
    {
        let id = db
            .ingest(
                feed,
                &[Entry {
                    external_id: Some(i.to_string()),
                    title: title.into(),
                    published,
                    ..Default::default()
                }],
                i as i64 / 2,
            )?
            .new[0];
        db.apply_effects(
            &[(
                id,
                perch_core::Effects {
                    score,
                    ..Default::default()
                },
            )],
            0,
            false,
        )?;
    }
    for (sort, asc) in [
        ("fetched", [1, 2, 3, 4, 5, 6]),
        ("updated", [1, 2, 3, 4, 5, 6]),
        ("score", [3, 1, 4, 6, 2, 5]),
        ("published", [2, 5, 6, 1, 3, 4]),
        ("title", [1, 3, 5, 6, 2, 4]),
        ("feed", [3, 4, 6, 1, 2, 5]),
    ] {
        for ascending in [false, true] {
            for search in ["", "is:unread"] {
                let mut opts = SearchOptions {
                    sort: sort.to_owned(),
                    ascending,
                    limit: Some(2),
                    ..page(search)
                };
                let mut actual = Vec::new();
                for _ in 0..4 {
                    let got = db.list(&opts)?;
                    let Some(last) = got.last() else {
                        break;
                    };
                    opts.before = Some((last.fetched, last.id));
                    actual.extend(got.into_iter().map(|a| a.id));
                }
                let mut expected = asc;
                if !ascending {
                    expected.reverse();
                }
                assert_eq!(actual, expected, "{sort} {ascending} {search}");
            }
        }
    }
    Ok(())
}
