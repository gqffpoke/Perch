//! Source format, Unicode and OPML fixtures; no external network.
use perch_fetch::{
    Error, MAX_BYTES, OpmlItem, discover, export_opml, parse, parse_opml, sensitive_url,
};
const BASE: &str = "https://feed.test/channel/index.xml";

fn doc(item: &str) -> String {
    format!(
        r#"<rss version="2.0"><channel><title>日本語</title><link>https://feed.test/</link><description>x</description><ttl>12</ttl><skipHours><hour>2</hour></skipHours><skipDays><day>Friday</day></skipDays><item>{item}</item></channel></rss>"#
    )
}

#[test]
fn rss_content_identity_url_and_schedule() {
    let data = doc(
        r#"<title>記事</title><link>https://feed.test/story</link><guid>external</guid><description>Hello</description><pubDate>Tue, 02 Jan 2024 12:00:00 GMT</pubDate><enclosure url="https://feed.test/m.mp3" length="234" type="audio/mpeg"/>"#,
    );
    let feed = parse(data.as_bytes(), BASE, None).unwrap();
    assert_eq!(feed.title, "日本語");
    assert_eq!(feed.ttl, Some(720));
    assert_eq!(feed.skip_hours, [2]);
    assert_eq!(feed.skip_days, ["friday"]);
    let entry = &feed.entries[0];
    assert_eq!(entry.title, "記事");
    assert_eq!(entry.published, Some(1704196800000));
    assert_eq!(entry.url.as_deref(), Some("https://feed.test/story"));
    assert_eq!(entry.external_id.as_deref(), Some("external"));
    assert_eq!(entry.attachments[0].size, Some(234));
}

#[test]
fn rss_legacy_rdf_atom_and_json() {
    for data in [
        r#"<rss version="0.91"><channel><title>News</title><item><title>Example</title></item></channel></rss>"#,
        r##"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://purl.org/rss/1.0/"><channel rdf:about="https://feed.test"><title>News</title></channel><item rdf:about="https://feed.test/story"><title>Example</title></item></rdf:RDF>"##,
        r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>News</title><entry><title>Example</title><id>urn:1</id><link href="/story"/></entry></feed>"#,
        r#"{"version":"https://jsonfeed.org/version/1","title":"News","items":[{"id":"1","title":"Example","content_text":"日本語"}]}"#,
        r#"{"version":"https://jsonfeed.org/version/1.1","title":"News","items":[{"title":"Example","content_html":"<p>Hello</p>"}]}"#,
    ] {
        let feed = parse(data.as_bytes(), BASE, None).unwrap();
        assert_eq!(feed.entries.len(), 1, "{data}");
        assert_eq!(feed.entries[0].title, "Example");
    }
}

#[test]
fn japanese_encodings_are_applied_once() {
    for encoding in [
        encoding_rs::SHIFT_JIS,
        encoding_rs::EUC_JP,
        encoding_rs::ISO_2022_JP,
        encoding_rs::UTF_8,
    ] {
        let xml = format!(
            r#"<?xml version="1.0" encoding="{}"?>{}"#,
            encoding.name(),
            doc("<title>漢字</title>")
        );
        let (bytes, _, bad) = encoding.encode(&xml);
        assert!(!bad);
        let feed = parse(&bytes, BASE, None).unwrap();
        assert_eq!(feed.title, "日本語", "{}", encoding.name());
        assert_eq!(feed.entries[0].title, "漢字");
    }
    let xml = doc("<title>全角テスト</title>");
    for big in [true, false] {
        let mut data = if big {
            vec![0xfe, 0xff]
        } else {
            vec![0xff, 0xfe]
        };
        for word in xml.encode_utf16() {
            data.extend(if big {
                word.to_be_bytes()
            } else {
                word.to_le_bytes()
            });
        }
        assert_eq!(
            parse(&data, BASE, None).unwrap().entries[0].title,
            "全角テスト"
        );
    }
    let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(&xml);
    assert_eq!(
        parse(&bytes, BASE, Some("Windows-31J")).unwrap().title,
        "日本語"
    );
}

#[test]
fn bad_items_are_isolated_and_no_synthetic_random_id() {
    let data = doc("<description>item without metadata</description><pubDate>broken</pubDate>");
    let feed = parse(data.as_bytes(), BASE, None).unwrap();
    assert_eq!(feed.entries[0].external_id, None);
    assert_eq!(feed.entries[0].published, None);
    let issue = &feed.diagnostics[0];
    assert!(issue.contains("ID") && issue.contains("date") && issue.contains("title"));
    let bad = r#"{"version":"https://jsonfeed.org/version/1","title":"Test","items":[{"title":"Good","content_text":"x"},{"title":23}]}"#;
    let result = parse(bad.as_bytes(), BASE, None).unwrap();
    assert_eq!(result.entries[0].title, "Good");
    assert_eq!(result.skipped, 1);
    assert_eq!(
        result
            .diagnostics
            .iter()
            .filter(|s| s.contains("skipped"))
            .count(),
        1
    );
    assert_eq!(parse(b"<broken", BASE, None).unwrap_err(), Error::Malformed);
    assert_eq!(
        parse(&vec![0; MAX_BYTES + 1], BASE, None).unwrap_err(),
        Error::TooLarge
    );
}

#[test]
fn discovery_resolves_without_fetching() {
    let html=br#"<html><head><base href="file:///test/"><base href="/entries/"><link rel="alternate" type="application/atom+xml" href="atom" title="Atom"><link rel="ALTERNATE external" type="application/feed+json; charset=UTF-8" href="../posts"><link rel="alternate" type="application/atom+xml" href="atom"><link rel="alternate" type="application/rss+xml" href="file:///home/secret"><link rel="alternate" type="application/rss+xml" href="?token=dummy"><link rel="canonical" type="application/rss+xml" href="skip"></head></html>"#;
    let found = discover(html, BASE, None).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].url, "https://feed.test/entries/atom");
    assert_eq!(found[1].url, "https://feed.test/posts");
}

#[test]
fn public_hierarchical_opml_roundtrip() {
    let data = r#"<opml version="2.0"><body><outline text="Rust &amp; UI"><outline text="日本/語"><outline text="A &quot;B&quot;" xmlUrl="https://site.test/feed?q=1&amp;c=2"/><outline xmlUrl="https://SITE.test:443/feed?q=1&amp;c=2"/><outline xmlUrl="file:///x"/><outline xmlUrl="https://user:password@site.test"/><outline xmlUrl="https://site.test/?api_key=secret"/><outline text="broken"/></outline></outline></body></opml>"#;
    let preview = parse_opml(data.as_bytes()).unwrap();
    assert_eq!((preview.skipped, preview.duplicates), (4, 1));
    let item = &preview.items[0];
    assert_eq!(item.folders, ["Rust & UI", "日本/語"]);
    assert_eq!(item.title, "A \"B\"");
    let xml = export_opml(&preview.items).unwrap();
    assert!(!xml.contains("secret"));
    assert_eq!(parse_opml(xml.as_bytes()).unwrap().items, preview.items);
    let invalid = OpmlItem {
        url: "https://site.test/?access_token=dummy".into(),
        title: String::new(),
        folders: vec![],
    };
    assert!(export_opml(&[invalid]).is_err());
    assert!(sensitive_url("https://site.test/?aPi-KeY=dummy"));
    assert!(
        parse_opml(br#"<!DOCTYPE opml [<!ENTITY x "bad">]><opml><body>&x;</body></opml>"#).is_err()
    );
}

#[test]
fn skip_calendar_and_permanent_closures() {
    use perch_fetch::next_allowed_time;
    let days = ["Thursday".into(), "FRIDAY".into()];
    assert_eq!(next_allowed_time(1, &[0, 1], &days), 50 * 3_600_000);
    assert_eq!(next_allowed_time(-1, &[], &days), -1);
    assert_eq!(
        next_allowed_time(0, &(0..24).collect::<Vec<_>>(), &[]),
        i64::MAX
    );
    assert_eq!(next_allowed_time(i64::MAX, &[], &[]), i64::MAX);
}

#[test]
fn one_broken_item_does_not_hide_healthy_xml_siblings() {
    let xml = r#"<rss version="2.0"><channel><title>試験</title>
        <item><title>A</title></item>
        <item><title>署名 & unescaped</title></item>
        <item><title>日本語</title></item>
        <item><description>Not closed</item>
        </channel></rss>"#;
    let feed = parse(xml.as_bytes(), BASE, None).unwrap();
    assert_eq!(
        feed.entries
            .iter()
            .map(|e| e.title.as_str())
            .collect::<Vec<_>>(),
        ["A", "日本語"]
    );
    assert_eq!(feed.skipped, 2);
    assert_eq!(
        feed.diagnostics
            .iter()
            .filter(|s| s.contains("Skipped malformed XML"))
            .count(),
        2
    );
    let bad = doc("<title>Bad & unescaped</title>");
    assert_eq!(
        parse(bad.as_bytes(), BASE, None).unwrap_err(),
        Error::Malformed
    );
    assert!(parse(b"<rss><channel><item><title>ok</title></item>", BASE, None).is_err());
}

#[test]
fn nested_secrets_and_token_fragments_do_not_cross_opml() {
    for value in [
        "https://news.test/?target=https%3A%2F%2Fhost.test%2F%3Ftoken%3Ddemo",
        "https://news.test/#access_token=demo",
        "https://news.test/?accessToken=demo",
        "https://news.test/?next=HTTPS%3A%2F%2Fanything.test%2F%3Fapi_key%3Ddemo",
        "https://news.test/?token=dummy?also=unknown",
    ] {
        assert!(sensitive_url(value), "{value}");
        let row = OpmlItem {
            url: value.to_owned(),
            title: "Test".to_owned(),
            folders: vec![],
        };
        assert!(export_opml(&[row]).is_err());
    }
    assert!(!sensitive_url("https://news.test/?q=token#article"));
}
