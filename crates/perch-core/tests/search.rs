use chrono::DateTime;
use perch_core::*;
use proptest::prelude::*;
use std::collections::HashMap;

fn at(text: &str) -> i64 {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .timestamp_millis()
}

fn source() -> Document {
    Document {
        title: "Ｔｏｋｙｏ: 京都入門".into(),
        body: "旅行 C# .ＮＥＴ ﾊﾟｿｺﾝ Résumé".into(),
        summary: "Rust News".into(),
        author: "Alice Smith".into(),
        url: "https://blog.example.org/2026/post?a=1".into(),
        feed: "Rust Blog".into(),
        folder: "Tech/Feeds".into(),
        tags: vec!["release".into()],
        feed_tags: vec!["C++".into()],
        has_attachment: true,
        published: Some(at("2026-12-15T15:00:00Z")),
        fetched: at("2026-12-15T18:00:00Z"),
        updated: at("2026-12-16T00:00:00Z"),
        score: 10,
        ..Document::default()
    }
}

#[test]
fn operator_binding_and_quoted_phrases() {
    for text in [
        "",
        "   ",
        "sushi OR ＲＵＳＴ AND Tokyo",
        "Tokyo OR Rust AND sushi",
        "NOT -title:京都",
        "((NOT sushi) AND 東京) OR \"Rust News\"",
        "((京都))NOT(札幌 OR 大阪)",
        "(title:京都 OR tag:release) is:unread score:>=10",
        "summary:\"Rust News\" author:\"Alice Smith\"",
        "C# .NET パソコン",
        "京 都",
        "domain:example.org url:\"blog.example.org/2026\"",
        "folder:Tech feedtag:C++",
        "has:attachment has:link has:summary has:body has:tag",
        "tag:release -has:image",
        "feed:\"Rust Blog\" author:ali title:tokyo",
        "https://blog.example.org OR Kyoto OR 京都",
        "is:unread NOT is:updated",
        "résumé",
        "title:\"Tokyo: 京都\"",
    ] {
        assert!(Query::parse(text).unwrap().matches(&source(), 0), "{text}");
    }
    for text in [
        "(Tokyo OR Rust) AND sushi",
        "東京 OR Rust AND 未読",
        "NOT (Rust AND 京都)",
        "domain:ample.org",
        "folder:Te",
        "tag:releas",
        "feedtag:C",
        "has:image",
        "resume",
        "ぱそこん",
        "is:hidden",
        "is:updated",
        "is:archived",
        "read:>=0",
        "is:starred",
    ] {
        assert!(!Query::parse(text).unwrap().matches(&source(), 0), "{text}");
    }
}

#[test]
fn international_domain_literals_follow_the_same_host_encoding_as_links() {
    let doc = Document {
        url: "https://news.例え.テスト/記事".into(),
        ..Document::default()
    };
    let q: Query = "domain:例え.テスト".parse().unwrap();
    assert!(q.matches(&doc, 0));
    assert!(
        Query::parse("domain:xn--r8jz45g.xn--zckzah")
            .unwrap()
            .matches(&doc, 0)
    );
    assert!(!Query::parse("domain:え.テスト").unwrap().matches(&doc, 0));
    assert!(
        !Query::parse("domain:例え.テスト/path")
            .unwrap()
            .matches(&doc, 0)
    );
    assert!(
        Query::parse("domain:/^news\\.xn--/")
            .unwrap()
            .matches(&doc, 0)
    );
}

#[test]
fn matching_fields_use_the_same_clock_as_the_query_and_do_not_echo_negation() {
    let q = Query::parse("京都 published:today NOT title:OSAKA").unwrap();
    let doc = source();
    let now = at("2026-12-16T00:00:00Z");
    let utc = Clock::new(now, "UTC").unwrap();
    let jst = Clock::new(now, "Asia/Tokyo").unwrap();
    assert_eq!(q.match_fields_at(&doc, &jst), ["title"]);
    assert!(q.match_fields_at(&doc, &utc).is_empty());
    let q =
        Query::parse("tag:/^release$/ folder:/^Tech/ feedtag:C++ author:Alice domain:example.org")
            .unwrap();
    assert_eq!(
        q.match_fields_at(&doc, &jst),
        ["tag", "folder", "feedtag", "author", "domain"]
    );
}

#[test]
fn regex_and_escapes() {
    for text in [
        r"author:/^alice (smith|jones)$/i",
        r"url:/\.org\/\d{4}\/post/",
        r#"body:/C# \.ＮＥＴ/"#,
        r"summary:/^R\w+t/",
    ] {
        let q = Query::parse(text).unwrap();
        assert!(q.has_regex() && q.matches(&source(), 0), "{text}");
    }
    assert!(
        !Query::parse(r"author:/alice/")
            .unwrap()
            .matches(&source(), 0)
    );
    let escaped = Document {
        body: r#"A "B" \ C"#.to_owned(),
        ..Default::default()
    };
    assert!(
        Query::parse(r#""A \"B\" \\ C""#)
            .unwrap()
            .matches(&escaped, 0)
    );
}

#[test]
fn comparison_operators_and_ranges_include_both_days() {
    let now = at("2026-12-16T00:00:00Z");
    let utc = Clock::new(now, "UTC").unwrap();
    let jst = Clock::new(now, "Asia/Tokyo").unwrap();
    let entry = source();
    let today = Query::parse("published:today").unwrap();
    assert!(today.matches_at(&entry, &jst));
    assert!(!today.matches_at(&entry, &utc));
    for text in [
        "published:yesterday",
        "published:>=2026-12-15",
        "published:<=2026-12-15",
        "published:2026-12-14..2026-12-15",
        "fetched:>=-7d",
        "fetched:-6h..now",
        "published:=2026-12-16T00:00:00+09:00",
        "updated:today",
        "score:10..11 score:>=10 score:!=11 score:<20 score:>9 score:<=10",
    ] {
        assert!(
            Query::parse(text).unwrap().matches_at(&entry, &utc),
            "{text}"
        );
    }
    for text in [
        "published:>2026-12-15",
        "published:<2026-12-15",
        "published:!=2026-12-15",
        "fetched:>-6h",
        "read:!=0",
        "score:-3..9",
    ] {
        assert!(
            !Query::parse(text).unwrap().matches_at(&entry, &utc),
            "{text}"
        );
    }
    assert!(Clock::new(now, "Not/AZone").is_err());
}

#[test]
fn calendar_days_follow_dst_without_assuming_twenty_four_hours() {
    let clock = Clock::new(at("2026-11-01T04:00:00Z"), "America/New_York").unwrap();
    let q = Query::parse("fetched:today").unwrap();
    let mut doc = source();
    // Nov 1 is 25 hours long: both 01:30 instances and the final hour are included.
    for utc in [
        "2026-11-01T05:30:00Z",
        "2026-11-01T06:30:00Z",
        "2026-11-02T04:59:59Z",
    ] {
        doc.fetched = at(utc);
        assert!(q.matches_at(&doc, &clock), "{utc}");
    }
    doc.fetched = at("2026-11-02T05:00:00Z");
    assert!(!q.matches_at(&doc, &clock));
}

#[test]
fn visibility_and_preview_are_not_user_filters() {
    let mut doc = source();
    doc.archived = true;
    doc.starred = true;
    assert!(Query::parse("is:starred").unwrap().visible(&doc, 0));
    assert!(!Query::parse("京都").unwrap().visible(&doc, 0));
    doc.starred = false;
    assert!(!Query::parse("-is:starred").unwrap().visible(&doc, 0));
    assert!(
        !Query::parse("is:read_later OR 京都")
            .unwrap()
            .visible(&doc, 0)
    );
    doc.starred = true;
    doc.hidden = true;
    assert!(!Query::parse("is:starred").unwrap().visible(&doc, 0));
    assert!(
        Query::parse("is:archived is:hidden")
            .unwrap()
            .visible(&doc, 0)
    );
    let one = Query::parse("旅").unwrap();
    assert!(!one.title_preview().matches(&doc, 0));
    assert!(one.matches(&doc, 0));
    assert!(
        Query::parse("body:旅 京")
            .unwrap()
            .title_preview()
            .matches(&doc, 0)
    );
    assert_eq!(
        Query::parse("京都 AND (Rust OR C#) NOT NOT 不在")
            .unwrap()
            .match_fields(&doc, 0),
        Vec::<&str>::new()
    );
    assert_eq!(
        Query::parse("京都 AND (Rust OR C#) NOT 不在")
            .unwrap()
            .match_fields(&doc, 0),
        ["title", "summary", "body"]
    );
}

#[test]
fn state_hints_only_include_unconditional_positive_predicates() {
    let q = Query::parse(
        r#"tag:Ｒｕｓｔ (tag:"日本 語" is:later) NOT tag:skip
        (is:unread OR tag:optional) tag:/regex/ feedtag:local has:link
        -is:hidden is:unconfirmed is:starred is:read-later"#,
    )
    .unwrap();
    assert_eq!(
        q.required_flags(),
        ["is:read_later", "is:updated", "is:starred"]
    );
    assert_eq!(q.required_tags(), ["rust", "日本 語"]);
    let q = Query::parse("is:read is:unread is:hidden is:archived").unwrap();
    assert_eq!(
        q.required_flags(),
        ["is:read", "is:unread", "is:hidden", "is:archived"]
    );
    assert!(q.required_tags().is_empty());
}

#[test]
fn candidate_hints_must_not_introduce_false_negatives() {
    let q =
        Query::parse("(title:日本 OR body:Rust) AND Kyoto summary:Ｃ＃ feed:abc NOT x").unwrap();
    assert_eq!(q.required_literals(), ["kyoto", "c#"]);
    assert_eq!(
        q.required_text_fields(),
        [("any", "kyoto"), ("summary", "c#")]
    );
    for expression in [
        "title:京都",
        "title:/Japan/ OR author:Rust",
        "score:>=0 NOT feed:ABC",
    ] {
        assert!(!Query::parse(expression).unwrap().requires_content());
    }
    for expression in [
        "NOT has:link",
        "title:京都 OR summary:test",
        "body:/x/",
        "has:image",
        "has:attachment",
        "has:summary",
        "has:body",
        "text",
    ] {
        assert!(Query::parse(expression).unwrap().requires_content());
    }
    for expression in ["title:/abc/", "NOT x", "is:read", "x OR y", "author:Rust"] {
        assert!(
            Query::parse(expression)
                .unwrap()
                .required_literals()
                .is_empty()
        );
    }
    let mut doc = source();
    let q = Query::parse("TOKYO C# .net パソコン").unwrap();
    assert!(q.matches(&doc, 0));
    doc.title = normalize(&doc.title);
    doc.body = normalize(&doc.body);
    doc.summary = normalize(&doc.summary);
    assert!(q.matches_normalized(&doc, 0));
}

#[test]
fn invalid_input_is_bounded_and_diagnostics_are_positioned() {
    for text in [
        "()",
        "(",
        "AND",
        "OR title:a",
        "NOT",
        "-",
        "-()",
        "x OR",
        "foo)",
        "a AND OR",
        "invalid:x",
        "title:",
        "is:wat",
        "has:wat",
        "author:\"a",
        "\"\"",
        "\"a\"b",
        "score:>=",
        "score:2..",
        "score:2147483648",
        "updated:today..",
        "read:>bad-date",
        "title://",
        "/x/g",
        "/(?=x)/",
        "title:/a",
        "search:no",
        "title:a\"b",
        "/[/",
        "published:-9223372036854775808w",
        "is:/read/",
        "body: /a/",
    ] {
        let err = Query::parse(text).unwrap_err();
        assert!(text.is_char_boundary(err.position), "{text}: {err}");
    }
    let err = Query::parse("京都 OR secret:untrusted").unwrap_err();
    assert_eq!(err.position, "京都 OR ".len());
    assert!(!err.to_string().contains("untrusted"));
    assert!(Query::parse(&"(".repeat(20_000)).is_err());
    assert!(Query::parse(&"a".repeat(65_537)).is_err());
    assert!(Query::parse(&"/a/ ".repeat(17)).is_err());
}

#[test]
fn saved_search_is_scoped_and_nonrecursive() {
    let defs = HashMap::from([
        ("rust".into(), "京都 OR Rust".into()),
        ("cycle".into(), "search:cycle".into()),
    ]);
    assert!(
        Query::parse_with("search:rust", &defs)
            .unwrap()
            .matches(&source(), 0)
    );
    assert!(
        !Query::parse_with("search:rust is:read", &defs)
            .unwrap()
            .matches(&source(), 0)
    );
    assert!(Query::parse_with("search:missing", &defs).is_err());
    assert!(Query::parse_with("search:cycle", &defs).is_err());
    assert!(Query::parse("search:rust").is_err());
    assert_eq!(completions("feed"), ["feed:", "feedtag:"]);
}

proptest! {
    #[test]
    fn arbitrary_queries_do_not_panic(text in ".{0,80}") {
        match Query::parse(&text) {
            Ok(query) => { let _ = query.matches(&source(), 0); }
            Err(error) => prop_assert!(text.is_char_boundary(error.position)),
        }
    }

    #[test]
    fn normalization_is_idempotent(text in ".{0,128}") {
        let original = normalize(&text);
        prop_assert_eq!(normalize(&original), original);
    }
}

// A tiny corpus with two deliveries per article. The expected values are
// hand-transcribed folded text, not derived using the production normalization,
// AST or index code. The selector preserves input order while de-duplicating.
#[test]
fn independent_sequential_oracle_covers_japanese_symbols_and_multi_source() {
    let fixture = [
        (9, "a", "京都旅行", "京都旅行"),
        (9, "b", "宇宙 Ｃ＃ Ⓐ", "宇宙 c# a"),
        (7, "b", "京都 ﾊﾟ .ＮＥＴ", "京都 パ .net"),
        (5, "a", "Cafe\u{301} ㍻", "café 平成"),
        (5, "a", "東京 Ｃ＃", "東京 c#"),
        (3, "b", "京都 京都", "京都 京都"),
    ];
    for term in [
        "京", "京都", "c#", ".net", "パ", "旅行", "宇宙", "a", "café", "平成", "大阪",
    ] {
        for feed in [None, Some("a"), Some("b")] {
            let expr = feed.map_or_else(|| term.to_string(), |f| format!("feed:{f} body:{term}"));
            let q = Query::parse(&expr).unwrap();
            let mut expected = vec![];
            let mut actual = vec![];
            for (id, name, body, reference) in fixture {
                if feed.is_none_or(|f| f == name)
                    && reference.contains(term)
                    && !expected.contains(&id)
                {
                    expected.push(id);
                }
                let doc = Document {
                    feed: name.into(),
                    body: body.into(),
                    ..Default::default()
                };
                if q.matches(&doc, 0) && !actual.contains(&id) {
                    actual.push(id);
                }
            }
            assert_eq!(expected, actual, "{expr}");
        }
    }
}

#[test]
fn highlights_use_original_regex_offsets_and_exclude_nonmatching_branches() {
    let original = "猫".repeat(70) + " Ｃ＃";
    let normalized = normalize(&original);
    let document = Document {
        summary: original.clone(),
        body: "unrelated".into(),
        ..Default::default()
    };
    let clock = Clock::new(0, "UTC").unwrap();
    let query = Query::parse(
        r"(is:starred AND summary:/Ｃ＃/) OR (summary:/猫/ AND summary:Ｃ＃ AND NOT body:/private/)",
    )
    .unwrap();
    let ranges = query.display_matches_at(&document, &clock).ranges(
        DisplayField::Summary,
        &original,
        &normalized,
    );
    assert_eq!(ranges.raw.len(), 64, "original-text ranges are bounded");
    assert!(
        ranges
            .raw
            .iter()
            .all(|&(start, end)| original.get(start..end) == Some("猫"))
    );
    assert_eq!((ranges.raw[0].0, ranges.raw[63].1), (0, "猫".len() * 64));
    assert_eq!(
        ranges
            .folded
            .iter()
            .map(|&(a, b)| &normalized[a..b])
            .collect::<Vec<_>>(),
        ["c#"]
    );
    assert!(
        Query::parse(r"summary:/^/")
            .unwrap()
            .display_matches()
            .ranges(DisplayField::Summary, &original, &normalized)
            .raw
            .is_empty(),
        "a zero-width regex may match but must not generate a display span"
    );
}

#[test]
fn out_of_range_query_clocks_do_not_turn_unresolvable_dates_into_matches() {
    let max = Clock::new(i64::MAX, "UTC").unwrap();
    let doc = Document {
        published: Some(0),
        ..Default::default()
    };
    for condition in ["published:today", "published:!=today", "published:<+1ms"] {
        assert!(
            !Query::parse(condition).unwrap().matches_at(&doc, &max),
            "{condition}"
        );
    }
    let at = Clock::new(1234, "local").unwrap();
    let doc = Document {
        published: Some(at.now_ms()),
        ..Default::default()
    };
    assert!(
        Query::parse("published:today published:now")
            .unwrap()
            .matches_at(&doc, &at)
    );
    assert!(Query::parse("fetched:-5fortnights").is_err());
}

#[test]
fn title_only_preview_narrows_negated_defaults_but_preserves_explicit_body_terms() {
    let document = Document {
        title: "森".into(),
        body: "京都".into(),
        ..Default::default()
    };
    let query = Query::parse("NOT 京").unwrap();
    assert!(!query.matches(&document, 0));
    assert!(query.title_preview().matches(&document, 0));
    assert!(
        !Query::parse("NOT body:京")
            .unwrap()
            .title_preview()
            .matches(&document, 0)
    );
}
