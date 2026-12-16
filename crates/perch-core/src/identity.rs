use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use url::Url;

macro_rules! id {
    ($name:ident, $label:literal) => {
        #[doc = $label]
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub i64);
        impl From<$name> for i64 {
            fn from(value: $name) -> Self {
                value.0
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

id!(
    ArticleId,
    "Persistent identifier shared by related deliveries."
);
id!(EntryId, "Persistent identifier of a single delivery.");
id!(FeedId, "Persistent subscription identifier.");
id!(
    FolderId,
    "Persistent folder identifier; root is represented by None."
);

/// Normalize text for literal matching, retaining punctuation, accents and kana script.
///
/// NFKC also composes half-width katakana and decomposed accents. A second
/// normalization composes characters introduced by Unicode lowercase mappings.
/// This is not a URL identity function.
///
/// ```
/// assert_eq!(perch_core::normalize("Ｃ＃ .ＮＥＴ ﾊﾟ"), "c# .net パ");
/// ```
pub fn normalize(text: &str) -> String {
    if text.is_ascii() {
        text.to_ascii_lowercase()
    } else {
        text.nfkc().flat_map(char::to_lowercase).nfkc().collect()
    }
}

fn parse_http(input: &str) -> Option<Url> {
    let url = Url::parse(input).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

/// Return the normalized HTTP(S) subscription identity, preserving all query parameters.
/// Invalid addresses and userinfo are rejected. The result may still contain a
/// sensitive query; callers must store secret URLs as references instead.
///
/// ```
/// assert_eq!(perch_core::subscription_url("HTTPS://EXAMPLE.ORG:443/?utm_source=rss").as_deref(),
///            Some("https://example.org/?utm_source=rss"));
/// ```
pub fn subscription_url(input: &str) -> Option<String> {
    parse_http(input).map(String::from)
}

/// Normalize an article link for deduplication, stripping known campaign parameters only.
/// Keep fragments, scheme, trailing slashes and the spelling/order of other parameters.
/// Returns `None` for non-HTTP(S), invalid or credential-bearing addresses.
///
/// ```
/// let key = perch_core::canonical_url("https://EXAMPLE.org:443/a?x=1&utm_source=feed#one");
/// assert_eq!(key.as_deref(), Some("https://example.org/a?x=1#one"));
/// ```
pub fn canonical_url(input: &str) -> Option<String> {
    let mut url = parse_http(input)?;
    if let Some(raw) = url.query() {
        // Serializing all pairs would rewrite %20 as + and x as x=.
        let mut keep = Vec::new();
        let mut removed = false;
        for part in raw.split('&') {
            let key = part.split_once('=').map_or(part, |(name, _)| name);
            let tracker = url::form_urlencoded::parse(key.as_bytes())
                .next()
                .is_some_and(|(name, _)| {
                    let name = name.to_ascii_lowercase();
                    name.starts_with("utm_")
                        || matches!(
                            name.as_str(),
                            "fbclid" | "gclid" | "dclid" | "msclkid" | "mc_cid" | "mc_eid"
                        )
                });
            if tracker {
                removed = true;
            } else {
                keep.push(part);
            }
        }
        if removed {
            let retained = (!keep.is_empty()).then(|| keep.join("&"));
            url.set_query(retained.as_deref());
        }
    }
    Some(url.into())
}
