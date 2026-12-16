use perch_core::*;
use proptest::prelude::*;

#[test]
fn identity_distinguishes_tracking_from_content_parameters() {
    let a = "HTTPS://ExAmPle.Com:443/path/?b=x%20y&utm_source=feed&gClId=foo&raw&a=9&a=7#tag";
    assert_eq!(
        canonical_url(a).as_deref(),
        Some("https://example.com/path/?b=x%20y&raw&a=9&a=7#tag")
    );
    assert_eq!(
        subscription_url(a).as_deref(),
        Some("https://example.com/path/?b=x%20y&utm_source=feed&gClId=foo&raw&a=9&a=7#tag")
    );
    assert_eq!(
        canonical_url("http://example.org:80?%75tm_x=a"),
        canonical_url("http://example.org/")
    );
    for distinct in [
        "http://example.com/path/?b=x%20y&raw&a=9&a=7#tag",
        "https://example.com/path?b=x%20y&raw&a=9&a=7#tag",
        "https://example.com/path/?b=x%20y&raw&a=9&a=7",
        "https://example.com/path/?b=x%20y&raw&a=7&a=9#tag",
        "https://example.com/path/?b=x%20y&raw&a=9&a=7&ref=foo#tag",
    ] {
        assert_ne!(canonical_url(a), canonical_url(distinct));
    }
}

#[test]
fn opaque_and_credential_bearing_urls_are_not_feed_identities() {
    for invalid in [
        "relative",
        "ftp://example.org",
        "file:///x",
        "data:,x",
        "javascript:foo",
        "https://a:b@host",
        "https://name@host",
    ] {
        assert!(canonical_url(invalid).is_none());
        assert!(subscription_url(invalid).is_none());
    }
}

#[test]
fn ids_are_integers_on_disk() {
    assert_eq!(serde_json::to_string(&ArticleId(1)).unwrap(), "1");
    assert_eq!(serde_json::from_str::<FeedId>("2").unwrap(), FeedId(2));
    assert_eq!(FolderId(3).to_string(), "3");
    assert_eq!(i64::from(EntryId(4)), 4);
}

#[test]
fn retention_and_flags_are_independent() {
    let mut state = ArticleState::default();
    assert!(state.protected(false));
    assert!(!state.unconfirmed());
    state.open(5);
    assert!(!state.protected(false));
    assert!(state.protected(true));
    state.set(Flag::Hidden, true, 78);
    assert!(!state.protected(false));
    state.set(Flag::Starred, true, 80);
    state.set(Flag::ReadLater, true, 81);
    assert!(state.protected(false));
    state.set(Flag::Starred, false, 82);
    assert!(state.protected(false));
    state.set(Flag::ReadLater, false, 83);
    assert!(!state.protected(false));
    state.revise(false);
    assert!(state.protected(false));
    assert!(state.unconfirmed());
    assert!(!state.set(Flag::Read, true, 84));
    assert!(state.unconfirmed());
    state.open(85);
    assert_eq!(state.read_at, Some(5));
    assert!(!state.unconfirmed() && state.hidden);
    state.revise(true);
    state.acknowledge();
    assert_eq!(state.read_at, None);
    assert!(state.protected(false));
}

proptest! {
    #[test]
    fn repeats_do_not_reset_retention(t0 in any::<i64>(), t1 in any::<i64>()) {
        let mut state=ArticleState::default();
        prop_assert!(state.set(Flag::Read,true,t0));
        prop_assert!(!state.set(Flag::Read,true,t1));
        prop_assert_eq!(state.read_at,Some(t0));
        state.set(Flag::Read,false,t1);
        state.open(t1);
        prop_assert_eq!(state.read_at,Some(t1));
    }

    #[test]
    fn normalized_url_is_idempotent(value in "[a-zA-Z0-9._~%=-]{1,128}") {
        let input = format!("https://EXAMPLE.org:443/feed?utm_source={value}&x={value}#q");
        let key = canonical_url(&input).unwrap();
        prop_assert_eq!(canonical_url(&key),Some(key));
    }
}
