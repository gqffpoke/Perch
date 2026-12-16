use crate::{Error, web_url};
use base64::Engine;
use reqwest::{
    RequestBuilder,
    header::{self, HeaderName, HeaderValue},
};
use std::time::{SystemTime, UNIX_EPOCH};
use url::{Origin, Url};

/// Explicitly authorized origins and request data. Deliberately not printable,
/// serializable or persisted as part of a subscription.
#[derive(Clone)]
pub struct Auth {
    allowed: Vec<Origin>,
    value: Value,
}

#[derive(Clone)]
enum Value {
    Header(HeaderName, HeaderValue),
    Cookies(Vec<Cookie>),
}

#[derive(Clone)]
struct Cookie {
    domain: String,
    children: bool,
    path: String,
    secure: bool,
    expires: u64,
    value: String,
}

impl Cookie {
    fn applies(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or_default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        (self.expires == 0 || now < self.expires)
            && (!self.secure || url.scheme() == "https")
            && (host == self.domain
                || self.children
                    && host
                        .strip_suffix(&self.domain)
                        .is_some_and(|s| s.ends_with('.')))
            && (url.path() == self.path
                || url
                    .path()
                    .strip_prefix(&self.path)
                    .is_some_and(|s| self.path.ends_with('/') || s.starts_with('/')))
    }

    fn parse(line: &str) -> Result<Self, Error> {
        let mut fields = line.splitn(7, '\t');
        let mut next = || {
            fields
                .next()
                .filter(|s| !s.chars().any(char::is_control))
                .ok_or(Error::Authentication)
        };
        let domain = next()?.trim_start_matches('.').to_ascii_lowercase();
        let children = flag(next()?)?;
        let path = next()?.to_owned();
        let secure = flag(next()?)?;
        let expires = next()?.parse().map_err(|_| Error::Authentication)?;
        let name = next()?;
        let value = next()?;
        if domain.is_empty()
            || name.is_empty()
            || !path.starts_with('/')
            || name.contains(['=', ';'])
            || value.contains(';')
        {
            return Err(Error::Authentication);
        }
        Ok(Self {
            domain,
            children,
            path,
            secure,
            expires,
            value: format!("{name}={value}"),
        })
    }
}

fn flag(value: &str) -> Result<bool, Error> {
    match value.to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(Error::Authentication),
    }
}

fn sensitive(value: &str) -> Result<HeaderValue, Error> {
    let mut result = HeaderValue::from_str(value).map_err(|_| Error::Authentication)?;
    result.set_sensitive(true);
    Ok(result)
}

impl Auth {
    /// Construct credentials for exact origins, not URL prefixes.
    /// A cookie file is passed as Netscape-format text, not its filesystem path.
    /// OAuth secrets are encoded [token sets](crate::oauth::Tokens).
    ///
    /// # Errors
    /// Rejects missing credentials, unsafe header names, malformed origins,
    /// invalid cookies and control characters.
    pub fn new(
        origins: &[String],
        kind: &str,
        username: Option<&str>,
        header: Option<&str>,
        secret: &str,
    ) -> Result<Self, Error> {
        if origins.is_empty() || secret.is_empty() {
            return Err(Error::Authentication);
        }
        let mut allowed = Vec::new();
        for s in origins {
            let url = web_url(s)?;
            if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
                return Err(Error::Authentication);
            }
            allowed.push(url.origin());
        }
        let value = match kind {
            "basic" => {
                let user = username
                    .filter(|s| !s.contains(':'))
                    .ok_or(Error::Authentication)?;
                let encoded =
                    base64::engine::general_purpose::STANDARD.encode(format!("{user}:{secret}"));
                Value::Header(
                    header::AUTHORIZATION,
                    sensitive(&format!("Basic {encoded}"))?,
                )
            }
            "bearer" => Value::Header(
                header::AUTHORIZATION,
                sensitive(&format!("Bearer {secret}"))?,
            ),
            "oauth2" => {
                let tokens: crate::oauth::Tokens =
                    serde_json::from_str(secret).map_err(|_| Error::Authentication)?;
                if tokens.access_token.is_empty() {
                    return Err(Error::Authentication);
                }
                Value::Header(
                    header::AUTHORIZATION,
                    sensitive(&format!("Bearer {}", tokens.access_token))?,
                )
            }
            "header" => {
                let name = HeaderName::from_bytes(header.ok_or(Error::Authentication)?.as_bytes())
                    .map_err(|_| Error::Authentication)?;
                if matches!(
                    name.as_str(),
                    "host"
                        | "connection"
                        | "content-length"
                        | "transfer-encoding"
                        | "te"
                        | "upgrade"
                        | "trailer"
                        | "expect"
                        | "referer"
                        | "via"
                        | "origin"
                        | "forwarded"
                        | "accept-encoding"
                        | "if-none-match"
                        | "if-modified-since"
                ) || name.as_str().starts_with("proxy-")
                    || name.as_str().starts_with("x-forwarded-")
                {
                    return Err(Error::Authentication);
                }
                Value::Header(name, sensitive(secret)?)
            }
            "cookie" => Value::Header(header::COOKIE, sensitive(secret)?),
            "cookie-file" => {
                let mut cookies = Vec::new();
                for line in secret.lines() {
                    let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
                    if !line.is_empty() && !line.starts_with('#') {
                        cookies.push(Cookie::parse(line)?);
                    }
                }
                if cookies.is_empty() {
                    return Err(Error::Authentication);
                }
                Value::Cookies(cookies)
            }
            _ => return Err(Error::Authentication),
        };
        Ok(Self { allowed, value })
    }

    pub(crate) fn apply(
        &self,
        url: &Url,
        request: RequestBuilder,
    ) -> Result<RequestBuilder, Error> {
        if !self.allowed.contains(&url.origin()) {
            return Ok(request);
        }
        Ok(match &self.value {
            Value::Header(name, value) => request.header(name, value.clone()),
            Value::Cookies(cookies) => {
                let raw = cookies
                    .iter()
                    .filter(|c| c.applies(url))
                    .map(|c| c.value.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                if raw.is_empty() {
                    request
                } else {
                    request.header(header::COOKIE, sensitive(&raw)?)
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_redirect_hop_checks_the_exact_scheme_host_and_port() {
        let auth = Auth::new(
            &["https://first.test".into(), "https://cdn.test:8443".into()],
            "bearer",
            None,
            None,
            "dummy",
        )
        .unwrap();
        let client = reqwest::Client::new();
        for (url, expected) in [
            ("https://first.test/path", true),
            ("https://first.test:443", true),
            ("https://cdn.test:8443/file", true),
            ("https://cdn.test/", false),
            ("http://first.test", false),
            ("https://first.test.other.test/", false),
            ("https://evil.test", false),
        ] {
            let request = auth
                .apply(&web_url(url).unwrap(), client.get(url))
                .unwrap()
                .build()
                .unwrap();
            let token = request.headers().get(header::AUTHORIZATION);
            assert_eq!(token.is_some(), expected);
            assert!(token.is_none_or(HeaderValue::is_sensitive));
        }
    }
}
