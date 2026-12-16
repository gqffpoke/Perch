//! Bounded feed and image transport, parsing, discovery and subscription exchange.
//!
//! All dates on entries are UTC milliseconds; HTTP freshness and retry hints
//! use seconds. No diagnostic includes a URL, response body or credential.
mod auth;
mod document;
pub mod oauth;
mod opml;
mod transport;
pub use auth::Auth;
pub use document::{Attachment, Candidate, Entry, Feed, discover, parse};
pub use opml::{OpmlItem, OpmlPreview, export_opml, parse_opml};
pub use transport::{Fetch, MAX_BYTES, Options, Redirect, fetch, fetch_image};

use url::Url;

/// True for an encoding label usable for an explicitly configured feed.
pub fn supports_encoding(label: &str) -> bool {
    encoding_rs::Encoding::for_label_no_replacement(label.as_bytes()).is_some()
}

/// Failures that can be safely surfaced in logs or diagnostics. HTTP status
/// codes are returned in [Fetch] even when the server rejects a request.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    /// A connect, read or total deadline expired.
    #[error("network timeout")]
    Timeout,
    /// Connectivity or I/O failure.
    #[error("network request failed")]
    Network,
    /// TLS negotiation failed, for example due to an untrusted certificate.
    #[error("TLS connection failed; check the server certificate or configured CA")]
    Tls,
    /// Malformed credentials or unsupported authentication scheme.
    #[error("authentication failed")]
    Authentication,
    /// Broken redirect, downgrade or hop limit exceeded.
    #[error("invalid or excessive redirects")]
    Redirect,
    /// Indirect local address (redirect, image or discovery) was blocked.
    #[error("indirect access to a local address was refused")]
    PrivateAddress,
    /// Input was not a supported feed, discovery page, or OPML document.
    #[error("could not parse document")]
    Malformed,
    /// The response exceeded the limit after decompression.
    #[error("response exceeds the configured size limit")]
    TooLarge,
    /// Only HTTP(S) addresses without embedded credentials are allowed.
    #[error("invalid web URL")]
    InvalidUrl,
    /// Invalid proxy, CA, timing, or validator.
    #[error("invalid transport options")]
    InvalidOptions,
    /// No decoder was found or the input had invalid byte sequences.
    #[error("unsupported or invalid character encoding")]
    UnsupportedEncoding,
    /// Invalid authorization response or token exchange failure.
    #[error("OAuth authorization failed")]
    OAuth,
    /// A valid response did not contain an image.
    #[error("invalid image response")]
    InvalidImage,
}

fn validate(url: Url) -> Result<Url, Error> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        Err(Error::InvalidUrl)
    } else {
        Ok(url)
    }
}

fn web_url(value: &str) -> Result<Url, Error> {
    if value.chars().any(char::is_control) {
        return Err(Error::InvalidUrl);
    }
    validate(Url::parse(value.trim()).map_err(|_| Error::InvalidUrl)?)
}

/// True when a URL contains user info or a conventional credential parameter.
/// Arbitrary, opaque secrets in paths still need explicit protection.
pub fn sensitive_url(value: &str) -> bool {
    sensitive_at(value, 0)
}

fn looks_like_web_url(value: &str) -> bool {
    value.trim().split_once(':').is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

fn sensitive_at(value: &str, depth: u8) -> bool {
    let Ok(url) = web_url(value) else {
        return true;
    };
    [url.query(), url.fragment()]
        .into_iter()
        .flatten()
        .flat_map(|part| part.split('?'))
        .any(|part| {
            url::form_urlencoded::parse(part.as_bytes()).any(|(k, v)| {
                let key = k.to_ascii_lowercase().replace('-', "_");
                matches!(
                    key.as_str(),
                    "key"
                        | "api_key"
                        | "accesstoken"
                        | "refreshtoken"
                        | "authtoken"
                        | "client_secret"
                        | "apikey"
                        | "password"
                        | "passwd"
                        | "secret"
                        | "auth"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "signature"
                        | "sig"
                        | "auth_token"
                        | "authorization"
                        | "session"
                        | "sessionid"
                        | "code"
                ) || key.ends_with("_token")
                    || key.starts_with("x_amz_")
                    || key.starts_with("x_goog_")
                    || (looks_like_web_url(&v) && (depth >= 3 || sensitive_at(&v, depth + 1)))
            })
        })
}

/// Advance a proposed refresh deadline (UTC milliseconds) over RSS skip hints.
/// Invalid entries are ignored. A feed forbidding every hour or every weekday
/// has no eligible instant and returns `i64::MAX` (manual refresh remains possible).
///
/// ```
/// use perch_fetch::next_allowed_time;
/// assert_eq!(next_allowed_time(1, &[0, 1], &[]), 7_200_000);
/// ```
pub fn next_allowed_time(at_ms: i64, hours: &[u8], days: &[String]) -> i64 {
    const HOUR: i64 = 3_600_000;
    const DAYS: [&str; 7] = [
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "monday",
        "tuesday",
        "wednesday",
    ];
    let mut unavailable = [false; 24];
    for &h in hours {
        if let Some(slot) = unavailable.get_mut(h as usize) {
            *slot = true;
        }
    }
    let closed = DAYS.map(|weekday| days.iter().any(|day| day.eq_ignore_ascii_case(weekday)));
    let mut at = at_ms;
    for _ in 0..168 {
        let h = at.div_euclid(HOUR);
        if !unavailable[h.rem_euclid(24) as usize]
            && !closed[h.div_euclid(24).rem_euclid(7) as usize]
        {
            return at;
        }
        at = at.saturating_add(HOUR - at.rem_euclid(HOUR));
    }
    i64::MAX
}
