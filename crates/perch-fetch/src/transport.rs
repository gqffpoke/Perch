use crate::{Auth, Candidate, Error, Feed, document, sensitive_url, validate, web_url};
use reqwest::{
    Client, Response, StatusCode,
    header::{self, HeaderMap},
};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::{Duration, SystemTime},
};
use tokio::time::timeout;
use url::Url;

/// Maximum decoded wire body accepted by the feed and image transports.
pub const MAX_BYTES: usize = 10 * 1024 * 1024;
#[cfg(windows)]
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";
#[cfg(not(windows))]
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";

/// Per-request overrides. CPU-bound parsing is moved off the async executor.
#[derive(Clone)]
pub struct Options {
    /// Previously committed validator.
    pub etag: Option<String>,
    /// Previously committed validator.
    pub last_modified: Option<String>,
    /// Omit validators; does not override a server retry deadline.
    pub force: bool,
    /// Optional explicit source character set.
    pub encoding: Option<String>,
    /// Exact origin credentials.
    pub auth: Option<Auth>,
    /// None or "system", "off", or an explicit HTTP(S)/SOCKS5 proxy URL.
    pub proxy: Option<String>,
    /// PEM certificates added to the native trust store.
    pub ca_file: Option<PathBuf>,
    /// Time allowed for a single connection.
    pub connect_timeout: Duration,
    /// Total deadline, including redirects.
    pub timeout: Duration,
    /// Override the platform-specific Chromium-style agent string.
    pub user_agent: Option<String>,
    /// Maximum number of redirects; the absolute cap is five.
    pub max_redirects: usize,
    /// Body limit, capped by [MAX_BYTES].
    pub max_bytes: usize,
    /// Require a publicly routable address for discovered rather than
    /// explicitly entered subscriptions.
    pub untrusted: bool,
    /// Use only the origin in address diagnostics and feed parser base URLs.
    pub sensitive: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            etag: None,
            last_modified: None,
            force: false,
            encoding: None,
            auth: None,
            proxy: None,
            ca_file: None,
            connect_timeout: Duration::from_secs(10),
            timeout: Duration::from_secs(30),
            user_agent: None,
            max_redirects: 5,
            max_bytes: MAX_BYTES,
            untrusted: false,
            sensitive: false,
        }
    }
}

/// One redirect hop (not applied permanently to the subscription).
#[derive(Clone, Debug)]
pub struct Redirect {
    /// Original redirect status code.
    pub status: u16,
    /// True if the URL has been redacted and must not be used for relocation.
    pub sensitive: bool,
    /// Destination; sensitive paths and queries are elided.
    pub url: String,
}

/// HTTP result. Cache validators are proposals only; commit them atomically
/// with the article data after a successful parse and storage transaction.
#[derive(Default)]
pub struct Fetch {
    /// HTTP status, including errors and 304.
    pub status: u16,
    /// Validator for conditional GET.
    pub etag: Option<String>,
    /// Last modification timestamp header.
    pub last_modified: Option<String>,
    /// The server forbids retaining HTTP cache metadata, including on a 304.
    pub no_store: bool,
    /// Retry-After delay, seconds.
    pub retry_after: Option<u64>,
    /// max-age/Expires/TTL delay, seconds.
    pub fresh_for: Option<u64>,
    /// HTTP freshness only, before combining the RSS TTL for display.
    pub cache_fresh_for: Option<u64>,
    /// Expanded payload length.
    pub bytes: usize,
    /// Parsed feed on success.
    pub feed: Option<Feed>,
    /// Feed discovery results, not automatically followed.
    pub candidates: Vec<Candidate>,
    /// Redirect trail, at most five hops.
    pub redirects: Vec<Redirect>,
    /// Effective URL, obscured when sensitive.
    pub final_url: String,
}

impl std::fmt::Debug for Fetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fetch")
            .field("status", &self.status)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

fn private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            let [a, b, ..] = v.octets();
            v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_multicast()
                || v.is_documentation()
                || a == 0
                || a >= 240
                || (a == 100 && (64..=127).contains(&b))
                || (a == 198 && matches!(b, 18 | 19))
                || (a == 192 && b == 0)
        }
        IpAddr::V6(v) => {
            // Require global unicast; exclude transition and documentation prefixes.
            let [a, b, ..] = v.segments();
            !(0x2000..0x4000).contains(&a)
                || a == 0x2002
                || (a == 0x2001 && (b <= 0x1ff || b == 0xdb8))
        }
    }
}

async fn client(url: &Url, opt: &Options, public: bool) -> Result<Client, Error> {
    let mut b = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .retry(reqwest::retry::never())
        .connect_timeout(opt.connect_timeout)
        .timeout(opt.timeout)
        .user_agent(opt.user_agent.as_deref().unwrap_or(USER_AGENT));
    if public {
        match url.host().ok_or(Error::InvalidUrl)? {
            url::Host::Domain(domain) => {
                let lowered = domain.trim_end_matches('.');
                if lowered == "localhost"
                    || lowered.ends_with(".localhost")
                    || lowered.ends_with(".local")
                    || !lowered.contains('.')
                {
                    return Err(Error::PrivateAddress);
                }
                let port = url.port_or_known_default().ok_or(Error::InvalidUrl)?;
                let addresses: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
                    .await
                    .map_err(|_| Error::Network)?
                    .collect();
                if addresses.is_empty() {
                    return Err(Error::Network);
                }
                if addresses.iter().any(|addr| private(addr.ip())) {
                    return Err(Error::PrivateAddress);
                }
                // Do not do a second local DNS lookup after verification.
                b = b.resolve_to_addrs(domain, &addresses);
            }
            url::Host::Ipv4(v) if private(v.into()) => return Err(Error::PrivateAddress),
            url::Host::Ipv6(v) if private(v.into()) => return Err(Error::PrivateAddress),
            _ => {}
        }
    }
    build_client(b, opt, false).await
}

pub(crate) async fn build_client(
    mut b: reqwest::ClientBuilder,
    opt: &Options,
    direct_loopback: bool,
) -> Result<Client, Error> {
    if direct_loopback {
        // Local callback/token traffic must not be forwarded to a system proxy.
        b = b.no_proxy();
    } else {
        match opt.proxy.as_deref() {
            None | Some("system") => {}
            Some("off") => b = b.no_proxy(),
            Some(value) => {
                let proxy = Url::parse(value).map_err(|_| Error::InvalidOptions)?;
                if !matches!(proxy.scheme(), "http" | "https" | "socks5" | "socks5h")
                    || !proxy.username().is_empty()
                    || proxy.password().is_some()
                    || proxy.query().is_some()
                    || proxy.fragment().is_some()
                    || !matches!(proxy.path(), "" | "/")
                {
                    return Err(Error::InvalidOptions);
                }
                b = b.proxy(reqwest::Proxy::all(proxy).map_err(|_| Error::InvalidOptions)?)
            }
        }
    }
    if let Some(path) = &opt.ca_file {
        let pem = tokio::fs::read(path)
            .await
            .map_err(|_| Error::InvalidOptions)?;
        let certs =
            reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| Error::InvalidOptions)?;
        if certs.is_empty() {
            return Err(Error::InvalidOptions);
        }
        b = b.tls_certs_merge(certs);
    }
    b.build().map_err(|_| Error::InvalidOptions)
}

pub(crate) fn communication(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else if error.is_builder() {
        Error::InvalidOptions
    } else {
        // Preserve a useful category without emitting reqwest's URL, hostname,
        // or platform certificate chain in a log, status message, or RPC.
        let mut cause = std::error::Error::source(&error);
        while let Some(c) = cause {
            if c.is::<native_tls::Error>()
                || c.downcast_ref::<std::io::Error>()
                    .and_then(std::io::Error::get_ref)
                    .is_some_and(|e| e.is::<native_tls::Error>())
            {
                return Error::Tls;
            }
            cause = c.source();
        }
        Error::Network
    }
}

fn public_url(url: &Url, secret: bool) -> String {
    if secret || sensitive_url(url.as_str()) {
        url.origin().ascii_serialization() + "/"
    } else {
        url.to_string()
    }
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn remaining(value: &str, now: SystemTime) -> Option<u64> {
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or_default().as_secs())
}

#[derive(Default)]
struct Caching {
    fresh_for: Option<u64>,
    no_store: bool,
}

fn caching(headers: &HeaderMap, now: SystemTime) -> Caching {
    let mut result = Caching::default();
    let mut no_cache = false;
    let mut max_age: Option<u64> = None;
    for value in headers
        .get_all(header::CACHE_CONTROL)
        .iter()
        .filter_map(|v| v.to_str().ok())
    {
        for item in value.split(',').map(str::trim) {
            let (key, value) = item.split_once('=').unwrap_or((item, ""));
            let key = key.trim();
            if key.eq_ignore_ascii_case("no-store") {
                result.no_store = true;
            } else if key.eq_ignore_ascii_case("no-cache") {
                no_cache = true;
            } else if key.eq_ignore_ascii_case("max-age") {
                let age = value.trim().trim_matches('"').parse::<u64>().unwrap_or(0);
                max_age = Some(max_age.map_or(age, |earlier| earlier.min(age)));
            }
        }
    }
    if no_cache || result.no_store {
        result.fresh_for = Some(0);
        return result;
    }
    let date = header_value(headers, "date").and_then(|v| httpdate::parse_http_date(v).ok());
    let apparent_age = date
        .and_then(|date| now.duration_since(date).ok())
        .unwrap_or_default()
        .as_secs();
    let age = header_value(headers, "age")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
        .max(apparent_age);
    let lifetime =
        max_age.or_else(|| remaining(header_value(headers, "expires")?, date.unwrap_or(now)));
    result.fresh_for = lifetime.map(|seconds| seconds.saturating_sub(age));
    result
}

pub(crate) async fn read_capped(mut response: Response, limit: usize) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(Error::TooLarge);
    }
    while let Some(chunk) = response.chunk().await.map_err(communication)? {
        if chunk.len() > limit - data.len() {
            return Err(Error::TooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

struct Wire {
    info: Fetch,
    body: Vec<u8>,
    content_type: String,
    base: Url,
}

async fn download(value: &str, opt: &Options, image: bool) -> Result<Wire, Error> {
    if opt.connect_timeout.is_zero() || opt.timeout.is_zero() || opt.max_bytes == 0 {
        return Err(Error::InvalidOptions);
    }
    let mut url = web_url(value)?;
    url.set_fragment(None);
    let initial = url.clone();
    let mut info = Fetch::default();
    let mut secret = opt.sensitive || sensitive_url(value);
    loop {
        let public = image || opt.untrusted || url.origin() != initial.origin();
        let client = client(&url, opt, public).await?;
        let accept = if image {
            "image/*"
        } else {
            concat!(
                "application/atom+xml, application/rss+xml, application/feed+json, ",
                "application/xml, text/xml, text/html;q=0.8, */*;q=0.1"
            )
        };
        let mut request = client.get(url.clone()).header(header::ACCEPT, accept);
        // Conditional metadata belongs to the requested URI. An ETag is
        // not authority to claim an independently redirected resource is cached.
        if !image && !opt.force && url == initial {
            if let Some(etag) = &opt.etag {
                request = request.header(header::IF_NONE_MATCH, etag);
            }
            if let Some(time) = &opt.last_modified {
                request = request.header(header::IF_MODIFIED_SINCE, time);
            }
        }
        if !image && let Some(auth) = &opt.auth {
            request = auth.apply(&url, request)?;
        }
        let response = request.send().await.map_err(communication)?;
        let status = response.status();
        let headers = response.headers();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if info.redirects.len() >= opt.max_redirects.min(5) {
                return Err(Error::Redirect);
            }
            let location = header_value(headers, "location")
                .filter(|value| !value.trim().is_empty())
                .ok_or(Error::Redirect)?;
            let mut next = validate(url.join(location).map_err(|_| Error::Redirect)?)
                .map_err(|_| Error::Redirect)?;
            if url.scheme() == "https" && next.scheme() != "https" {
                return Err(Error::Redirect);
            }
            secret |= sensitive_url(next.as_str());
            next.set_fragment(None);
            info.redirects.push(Redirect {
                status: status.as_u16(),
                url: public_url(&next, secret),
                sensitive: secret,
            });
            url = next;
            continue;
        }
        info.status = status.as_u16();
        info.final_url = public_url(&url, secret);
        info.retry_after = header_value(headers, "retry-after").and_then(|s| {
            s.trim()
                .parse()
                .ok()
                .or_else(|| remaining(s, SystemTime::now()))
        });
        let cache = caching(headers, SystemTime::now());
        info.no_store = cache.no_store;
        info.fresh_for = cache.fresh_for;
        info.cache_fresh_for = cache.fresh_for;
        if !cache.no_store
            && url == initial
            && (status.is_success() || status == StatusCode::NOT_MODIFIED)
        {
            info.etag = header_value(headers, "etag").map(str::to_owned);
            info.last_modified = header_value(headers, "last-modified").map(str::to_owned);
        }
        let content_type = header_value(headers, "content-type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let body = if status.is_success() {
            read_capped(response, opt.max_bytes.min(MAX_BYTES)).await?
        } else {
            Vec::new()
        };
        info.bytes = body.len();
        // Query secrets must not propagate into relative links. Preserve the
        // parent path only when the user did not mark the URL as an opaque secret.
        let mut base = if opt.sensitive {
            web_url(&info.final_url)?
        } else {
            url
        };
        if sensitive_url(base.as_str()) {
            base.set_query(None);
        }
        return Ok(Wire {
            info,
            body,
            content_type,
            base,
        });
    }
}

/// Retrieve a feed or discover advertised feeds on an HTML page. Non-success
/// status codes (including 304) are reported without parsing a response body.
///
/// # Errors
/// Invalid input, oversize documents, indirect local connections, transport
/// errors and parse failures preserve the caller's previously saved data.
pub fn fetch(
    url: &str,
    options: &Options,
) -> impl Future<Output = Result<Fetch, Error>> + Send + 'static {
    // Keep a request's settings snapshot owned by the future. In particular
    // callers can hand it to a scheduler without lending an options object.
    fetch_owned(url.to_owned(), options.clone())
}

async fn fetch_owned(url: String, options: Options) -> Result<Fetch, Error> {
    let Wire {
        mut info,
        body,
        content_type,
        base,
    } = timeout(options.timeout, download(&url, &options, false))
        .await
        .map_err(|_| Error::Timeout)??;
    if !(200..300).contains(&info.status) {
        return Ok(info);
    }
    let encoding = options.encoding.clone();
    tokio::task::spawn_blocking(move || {
        let hint = content_type
            .split(';')
            .filter_map(|v| v.trim().split_once('='))
            .find(|(k, _)| k.trim() == "charset")
            .map(|(_, v)| v.trim_matches(['"', '\'', ' ']));
        let text = document::decode_http(&body, encoding.as_deref(), hint)?;
        let prefix = text
            .chars()
            .take(512)
            .collect::<String>()
            .to_ascii_lowercase();
        if prefix.starts_with("<!doctype html")
            || prefix.starts_with("<html")
            || prefix.starts_with("<head")
            || prefix.starts_with("<link")
            || content_type.starts_with("text/html")
                && !prefix.starts_with("<rss")
                && !prefix.starts_with("<feed")
        {
            info.candidates = document::discover_text(&text, &base)?;
            if info.candidates.is_empty() {
                return Err(Error::Malformed);
            }
        } else {
            let feed = document::parse_text(&text, &base)?;
            if feed.skipped > 0 {
                // Partial imports must be retried even on servers with validators.
                info.etag = None;
                info.last_modified = None;
            }
            info.fresh_for = info.fresh_for.max(feed.ttl);
            info.feed = Some(feed);
        }
        Ok(info)
    })
    .await
    .map_err(|_| Error::Malformed)?
}

/// Fetch an explicitly requested external image. Apply the same decoded limit
/// as feeds; never load private addresses, embedded SVG or local files.
///
/// # Errors
/// Rejects non-images and inaccessible, oversized or unsafe resources.
pub async fn fetch_image(url: &str, options: &Options) -> Result<Vec<u8>, Error> {
    let result = timeout(options.timeout, download(url, options, true))
        .await
        .map_err(|_| Error::Timeout)??;
    if !(200..300).contains(&result.info.status)
        || !result.content_type.starts_with("image/")
        || result.content_type.starts_with("image/svg")
        || result.body.is_empty()
    {
        return Err(Error::InvalidImage);
    }
    Ok(result.body)
}
