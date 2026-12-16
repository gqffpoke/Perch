use crate::{Error, MAX_BYTES, sensitive_url, validate, web_url};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use feed_rs::parser::Builder;
use regex::Regex;
use scraper::{Html, Selector};
use serde::Serialize;
use std::{collections::HashSet, sync::OnceLock};
use url::Url;

/// One enclosure or media content link. No attachment is downloaded by parsing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Attachment {
    /// Absolute URL.
    pub url: String,
    /// Advertised media type.
    pub mime: Option<String>,
    /// Advertised byte length, not a trusted upper limit.
    pub size: Option<u64>,
}

/// One delivery. The article identity is resolved by storage, not feed-rs.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Entry {
    /// Stable upstream ID, never a random fallback.
    pub external_id: Option<String>,
    /// Visible title, possibly synthesized.
    pub title: String,
    /// Absolute article URL.
    pub url: Option<String>,
    /// Comma-separated author names.
    pub author: String,
    /// Feed summary, possibly HTML.
    pub summary: String,
    /// Full content provided by the feed only.
    pub body: String,
    /// UTC publication time in milliseconds.
    pub published: Option<i64>,
    /// Media in source order.
    pub attachments: Vec<Attachment>,
}

/// Parsed subscription data and syndication hints.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Feed {
    /// Feed name, falling back to the origin host.
    pub title: String,
    /// Successfully parsed deliveries.
    pub entries: Vec<Entry>,
    /// RSS time to live, converted to seconds.
    pub ttl: Option<u64>,
    /// UTC hours to skip.
    pub skip_hours: Vec<u8>,
    /// English weekday names, lowercase.
    pub skip_days: Vec<String>,
    /// Number of isolated malformed entries; do not advance validators if nonzero.
    pub skipped: usize,
    /// Non-sensitive diagnostics indexed by entry position where possible.
    pub diagnostics: Vec<String>,
}

/// A possible subscription advertised by an HTML page. Must be confirmed before fetching.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Candidate {
    /// Resolved, unique URL.
    pub url: String,
    /// Link title or media type.
    pub title: String,
}

fn declaration() -> Result<&'static Regex, Error> {
    static DECL: OnceLock<Result<Regex, regex::Error>> = OnceLock::new();
    DECL.get_or_init(|| Regex::new(r#"(?i)(?:encoding|charset)\s*=\s*["']?([a-z0-9._-]+)"#))
        .as_ref()
        .map_err(|_| Error::Malformed)
}

pub(crate) fn decode(bytes: &[u8], encoding: Option<&str>) -> Result<String, Error> {
    decode_http(bytes, encoding, None)
}

pub(crate) fn decode_http(
    bytes: &[u8],
    encoding: Option<&str>,
    charset: Option<&str>,
) -> Result<String, Error> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    let signature = if bytes.starts_with(b"<\x00") {
        Some(UTF_16LE)
    } else if bytes.starts_with(b"\x00<") {
        Some(UTF_16BE)
    } else {
        None
    };
    let xml = prefix.trim_start().starts_with("<?xml");
    let hint = if xml {
        declaration()?.captures(prefix.split("?>").next().unwrap_or_default())
    } else if prefix.trim_start().starts_with('<') && prefix.to_ascii_lowercase().contains("<meta")
    {
        declaration()?.captures(&prefix)
    } else {
        None
    };
    let label = encoding
        .or(charset.filter(|hint| !hint.trim().is_empty()))
        .or_else(|| hint.as_ref().and_then(|c| c.get(1).map(|s| s.as_str())));
    let (codec, offset) = if let Some(info) = Encoding::for_bom(bytes) {
        info
    } else if let Some(codec) = signature {
        (codec, 0)
    } else if let Some(label) = label {
        (
            Encoding::for_label(label.as_bytes()).ok_or(Error::UnsupportedEncoding)?,
            0,
        )
    } else {
        (UTF_8, 0)
    };
    let (text, bad) = codec.decode_without_bom_handling(&bytes[offset..]);
    if bad {
        return Err(Error::UnsupportedEncoding);
    }
    // Bytes are UTF-8 now. Remove the original XML declaration so the XML
    // decoder cannot apply a legacy encoding a second time.
    let text = text.trim_start();
    let text = if text
        .strip_prefix("<?xml")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_whitespace())
    {
        text.split_once("?>")
            .ok_or(Error::Malformed)?
            .1
            .trim_start()
    } else {
        text
    };
    if text.len() > MAX_BYTES * 3 {
        return Err(Error::TooLarge);
    }
    Ok(text.to_owned())
}

fn resolved(base: &Url, s: &str) -> Option<String> {
    if s.trim().is_empty() {
        return None;
    }
    base.join(s.trim())
        .ok()
        .and_then(|u| validate(u).ok())
        .filter(|u| !sensitive_url(u.as_str()))
        .map(Into::into)
}

/// Detect explicit feed declarations (not arbitrary page links) in HTML.
/// Relative addresses respect the document's first valid base URL.
///
/// # Errors
/// Returns an error on an invalid base URL, decoder failure or oversized input.
pub fn discover(
    bytes: &[u8],
    base_url: &str,
    encoding: Option<&str>,
) -> Result<Vec<Candidate>, Error> {
    let text = decode(bytes, encoding)?;
    let base = web_url(base_url)?;
    discover_text(&text, &base)
}

pub(crate) fn discover_text(text: &str, base: &Url) -> Result<Vec<Candidate>, Error> {
    let doc = Html::parse_document(text);
    let selector =
        Selector::parse("base[href],link[href][rel][type]").map_err(|_| Error::Malformed)?;
    let base = doc
        .select(&selector)
        .filter(|e| e.value().name() == "base")
        .find_map(|e| e.attr("href").and_then(|href| resolved(base, href)))
        .and_then(|href| web_url(&href).ok())
        .unwrap_or_else(|| base.clone());
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for node in doc.select(&selector) {
        if !node.attr("rel").is_some_and(|v| {
            v.split_ascii_whitespace()
                .any(|s| s.eq_ignore_ascii_case("alternate"))
        }) {
            continue;
        }
        let ty = node
            .attr("type")
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !matches!(
            ty.as_str(),
            "application/rss+xml"
                | "application/atom+xml"
                | "application/feed+json"
                | "application/rdf+xml"
                | "application/json"
        ) {
            continue;
        }
        if let Some(url) = node.attr("href").and_then(|s| resolved(&base, s))
            && seen.insert(url.clone())
        {
            let title = node.attr("title").unwrap_or(&ty).to_owned();
            items.push(Candidate { url, title });
        }
    }
    Ok(items)
}

/// Parse XML (RSS, RDF or Atom) or JSON Feed. Dates remain optional.
///
/// # Errors
/// Rejects oversized, unsupported and unparseable documents.
pub fn parse(bytes: &[u8], base_url: &str, encoding: Option<&str>) -> Result<Feed, Error> {
    let base = web_url(base_url)?;
    parse_text(&decode(bytes, encoding)?, &base)
}

// A malformed entry can be omitted only when its complete outer boundary
// is known. Do not try to repair damaged channel structure or external DTDs.
fn broken_entry(text: &str, at: roxmltree::TextPos) -> Option<std::ops::Range<usize>> {
    use quick_xml::{Reader, events::Event};
    let row = text
        .split_inclusive('\n')
        .take(at.row.checked_sub(1)? as usize)
        .map(str::len)
        .sum::<usize>();
    let point = row
        + text
            .get(row..)?
            .char_indices()
            .nth(at.col.checked_sub(1)? as usize)?
            .0;
    let mut r = Reader::from_str(text);
    r.config_mut().allow_dangling_amp = true;
    r.config_mut().check_end_names = false;
    let mut start = None;
    loop {
        let pos = r.buffer_position() as usize;
        match r.read_event().ok()? {
            Event::Start(tag) if matches!(tag.local_name().as_ref(), "entry" | "item") => {
                if start.is_some() {
                    return None;
                }
                start = Some((pos, tag.name().as_ref().to_owned()));
            }
            Event::End(tag) if matches!(tag.local_name().as_ref(), "entry" | "item") => {
                let (from, name) = start.take()?;
                if tag.name().as_ref() != name {
                    return None;
                }
                let range = from..r.buffer_position() as usize;
                if range.contains(&point) {
                    return Some(range);
                }
            }
            Event::Eof | Event::DocType(_) => return None,
            _ => {}
        }
    }
}

pub(crate) fn parse_text(text: &str, base: &Url) -> Result<Feed, Error> {
    let parser = Builder::new()
        .base_uri(Some(base.as_str()))
        .id_generator(|_, _, _| String::new())
        .build();
    let mut result = Feed::default();
    let mut source_xml = std::borrow::Cow::Borrowed(text);
    let mut repaired = String::new();
    let mut copy_from = 0;
    if text.starts_with('<') {
        if text.contains("<!DOCTYPE") {
            return Err(Error::Malformed);
        }
        // Prevent recursive processing of unbounded nested XML and entity expansion.
        let doc = loop {
            let options = roxmltree::ParsingOptions {
                nodes_limit: 300_000,
                ..Default::default()
            };
            match roxmltree::Document::parse_with_options(&source_xml, options) {
                Ok(doc) => break doc,
                Err(error) if result.skipped < 8 => {
                    let pos = error.pos();
                    let range = broken_entry(&source_xml, pos).ok_or(Error::Malformed)?;
                    result
                        .diagnostics
                        .push(format!("Skipped malformed XML entry at line {}", pos.row));
                    result.skipped += 1;
                    source_xml.to_mut().replace_range(range, "");
                }
                Err(_) => return Err(Error::Malformed),
            }
        };
        let text = &*source_xml;
        for node in doc.descendants().filter(|n| n.is_element()) {
            if node.ancestors().nth(128).is_some() {
                return Err(Error::Malformed);
            }
            // feed-rs 3 drops RSS 1.0 items with only rdf:about. Supply that
            // canonical address as the missing link before calling the parser.
            if node.has_tag_name(("http://purl.org/rss/1.0/", "item"))
                && !node
                    .children()
                    .any(|n| n.has_tag_name(("http://purl.org/rss/1.0/", "link")))
                && let Some(about) =
                    node.attribute(("http://www.w3.org/1999/02/22-rdf-syntax-ns#", "about"))
                && let Some(link) = resolved(base, about)
                && let Some(closing) = text[node.range()].rfind("</")
            {
                let split = node.range().start + closing;
                if split < copy_from {
                    return Err(Error::Malformed);
                }
                repaired.push_str(&text[copy_from..split]);
                repaired.push_str("<link xmlns=\"http://purl.org/rss/1.0/\">");
                repaired.push_str(&quick_xml::escape::escape(&link));
                repaired.push_str("</link>");
                copy_from = split;
                result
                    .diagnostics
                    .push("Recovered an RSS 1.0 link from rdf:about".to_owned());
            }
            if let Some(parent) = node.parent_element()
                && let Some(channel) = parent.parent_element()
                && channel.tag_name().name() == "channel"
                && channel
                    .parent_element()
                    .is_some_and(|root| root.parent_element().is_none())
                && let Some(raw) = node.text().map(str::trim)
            {
                match (parent.tag_name().name(), node.tag_name().name()) {
                    ("skipHours", "hour") => {
                        if let Ok(hour @ 0..=23) = raw.parse::<u8>()
                            && !result.skip_hours.contains(&hour)
                        {
                            result.skip_hours.push(hour);
                        }
                    }
                    ("skipDays", "day") => {
                        let name = raw.to_ascii_lowercase();
                        if matches!(
                            name.as_str(),
                            "monday"
                                | "tuesday"
                                | "wednesday"
                                | "thursday"
                                | "friday"
                                | "saturday"
                                | "sunday"
                        ) && !result.skip_days.contains(&name)
                        {
                            result.skip_days.push(name);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let text = &*source_xml;
    let text = if copy_from == 0 {
        text
    } else {
        repaired.push_str(&text[copy_from..]);
        &repaired
    };
    let parsed = match parser.parse(text.as_bytes()) {
        Ok(feed) => feed,
        Err(_) if text.starts_with('{') => {
            // Isolate a malformed JSON item without silently replacing a
            // broken feed with an empty success; keep source indexes for repair.
            let mut source: serde_json::Value =
                serde_json::from_str(text).map_err(|_| Error::Malformed)?;
            let items = source
                .get_mut("items")
                .and_then(serde_json::Value::as_array_mut)
                .ok_or(Error::Malformed)?;
            let mut index = 0;
            items.retain(|item| {
                index += 1;
                let obj = serde_json::json!({
                    "version": "https://jsonfeed.org/version/1.1",
                    "title": "",
                    "items": [item],
                });
                let parsed = parser.parse(obj.to_string().as_bytes()).is_ok();
                if !parsed {
                    result.skipped += 1;
                    result
                        .diagnostics
                        .push(format!("Item {index} skipped: invalid fields"));
                }
                parsed
            });
            if items.is_empty() {
                return Err(Error::Malformed);
            }
            parser
                .parse(source.to_string().as_bytes())
                .map_err(|_| Error::Malformed)?
        }
        Err(_) => return Err(Error::Malformed),
    };
    if result.skipped > 0 && parsed.entries.is_empty() {
        return Err(Error::Malformed);
    }
    result.title = parsed
        .title
        .map(|t| t.content)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| base.host_str().unwrap_or_default().to_owned());
    result.ttl = parsed.ttl.map(|m| u64::from(m) * 60);
    for (idx, entry) in parsed.entries.into_iter().enumerate() {
        let mut attachments = Vec::new();
        let mut url = None;
        for link in entry.links {
            let Some(href) = resolved(base, &link.href) else {
                continue;
            };
            let rel = link.rel.as_deref().unwrap_or_default();
            if rel == "enclosure"
                || (rel.is_empty()
                    && link.media_type.is_some()
                    && parsed.feed_type == feed_rs::model::FeedType::JSON)
            {
                attachments.push(Attachment {
                    url: href,
                    mime: link.media_type,
                    size: link.length,
                });
            } else if url.is_none() && matches!(rel, "" | "alternate") {
                url = Some(href);
            }
        }
        for media in entry.media.into_iter().flat_map(|m| m.content) {
            if let Some(link) = media.url.and_then(|link| resolved(base, link.as_str()))
                && !attachments.iter().any(|a| a.url == link)
            {
                attachments.push(Attachment {
                    url: link,
                    mime: media.content_type.map(|m| m.to_string()),
                    size: media.size,
                });
            }
        }
        let authors = if entry.authors.is_empty() {
            &parsed.authors
        } else {
            &entry.authors
        };
        let author = authors
            .iter()
            .filter_map(|a| a.name.as_deref())
            .collect::<Vec<_>>()
            .join(", ");
        let summary = entry.summary.map(|t| t.content).unwrap_or_default();
        let body = entry.content.and_then(|c| c.body).unwrap_or_default();
        let published = entry
            .published
            .or(entry.updated)
            .map(|t| t.timestamp().as_millisecond());
        let external_id = (!entry.id.trim().is_empty()
            && !(crate::looks_like_web_url(&entry.id) && sensitive_url(&entry.id)))
        .then_some(entry.id);
        let title = entry
            .title
            .map(|t| t.content)
            .filter(|t| !t.trim().is_empty());
        let mut issues = Vec::new();
        if external_id.is_none() {
            issues.push("no usable source ID");
        }
        if published.is_none() {
            issues.push("missing or invalid date");
        }
        if title.is_none() {
            issues.push("missing title");
        }
        if !issues.is_empty() {
            result
                .diagnostics
                .push(format!("Item {}: {}", idx + 1, issues.join(", ")));
        }
        let title = title
            .or_else(|| url.clone())
            .unwrap_or_else(|| "Untitled".into());
        result.entries.push(Entry {
            external_id,
            title,
            url,
            author,
            summary,
            body,
            published,
            attachments,
        });
    }
    Ok(result)
}
