use crate::{Error, document::decode, sensitive_url, web_url};
use quick_xml::{
    Writer,
    events::{BytesDecl, BytesEnd, BytesStart, Event},
};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

/// A public subscription with an outer-to-inner folder path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OpmlItem {
    /// HTTP(S) subscription address, without credentials.
    pub url: String,
    /// Display name.
    pub title: String,
    /// Parent folder names, not a slash-separated string.
    pub folders: Vec<String>,
}

/// Import plan, independent of any writes to the profile.
#[derive(Clone, Debug, Default, Serialize)]
pub struct OpmlPreview {
    /// First valid occurrence of each unique normalized subscription URL.
    pub items: Vec<OpmlItem>,
    /// Invalid or credential-bearing items.
    pub skipped: usize,
    /// Later occurrences of a previously seen URL.
    pub duplicates: usize,
}

fn name(node: roxmltree::Node<'_, '_>) -> Option<String> {
    node.attribute("title")
        .or_else(|| node.attribute("text"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Validate OPML and enumerate changes without modifying the profile.
/// Duplicate URLs (including default ports) are merged. Invalid subscriptions
/// and those containing credentials are counted rather than propagated.
///
/// # Errors
/// Returns a parse error on malformed document structure, DTD or excess depth.
pub fn parse_opml(bytes: &[u8]) -> Result<OpmlPreview, Error> {
    let text = decode(bytes, None)?;
    let doc = roxmltree::Document::parse_with_options(
        &text,
        roxmltree::ParsingOptions {
            nodes_limit: 300_000,
            ..Default::default()
        },
    )
    .map_err(|_| Error::Malformed)?;
    let root = doc.root_element();
    if !root.has_tag_name("opml") {
        return Err(Error::Malformed);
    }
    let body = root
        .children()
        .find(|n| n.has_tag_name("body"))
        .ok_or(Error::Malformed)?;
    let mut seen = HashSet::new();
    let mut preview = OpmlPreview::default();
    for node in body.descendants().filter(|n| n.has_tag_name("outline")) {
        if node.ancestors().nth(68).is_some() {
            return Err(Error::Malformed);
        }
        let raw = node
            .attributes()
            .find(|a| a.name().eq_ignore_ascii_case("xmlUrl"))
            .map(|a| a.value());
        let Some(raw) = raw else {
            if !node.children().any(|c| c.has_tag_name("outline")) {
                preview.skipped += 1;
            }
            continue;
        };
        let Some(mut url) = web_url(raw).ok().filter(|u| !sensitive_url(u.as_str())) else {
            preview.skipped += 1;
            continue;
        };
        url.set_fragment(None);
        let url = String::from(url);
        if !seen.insert(url.clone()) {
            preview.duplicates += 1;
            continue;
        }
        let mut folders = node
            .ancestors()
            .skip(1)
            .take_while(|p| *p != body)
            .filter(|p| p.has_tag_name("outline"))
            .filter_map(name)
            .collect::<Vec<_>>();
        folders.reverse();
        let title = name(node).unwrap_or_else(|| url.clone());
        preview.items.push(OpmlItem {
            url,
            title,
            folders,
        });
    }
    Ok(preview)
}

#[derive(Default)]
struct Folder<'a> {
    children: BTreeMap<&'a str, Folder<'a>>,
    feeds: Vec<&'a OpmlItem>,
}

impl Folder<'_> {
    fn write(&self, w: &mut Writer<Vec<u8>>) -> Result<(), Error> {
        for (name, child) in &self.children {
            let mut tag = BytesStart::new("outline");
            tag.push_attribute(("text", *name));
            w.write_event(Event::Start(tag))
                .map_err(|_| Error::Malformed)?;
            child.write(w)?;
            w.write_event(Event::End(BytesEnd::new("outline")))
                .map_err(|_| Error::Malformed)?;
        }
        for item in &self.feeds {
            let mut row = BytesStart::new("outline");
            row.push_attribute(("type", "rss"));
            row.push_attribute(("text", item.title.as_str()));
            row.push_attribute(("xmlUrl", item.url.as_str()));
            w.write_event(Event::Empty(row))
                .map_err(|_| Error::Malformed)?;
        }
        Ok(())
    }
}

/// Export the public subscriptions as UTF-8 OPML. Reject the entire request
/// rather than accidentally write a password, known token or nested login URL.
///
/// # Errors
/// Rejects credential-bearing URLs, invalid characters or excess folder depth.
pub fn export_opml(items: &[OpmlItem]) -> Result<String, Error> {
    let mut root = Folder::default();
    for item in items {
        if sensitive_url(&item.url)
            || item.folders.len() > 64
            || item
                .folders
                .iter()
                .chain([&item.title])
                .any(|v| v.chars().any(char::is_control))
        {
            return Err(Error::InvalidUrl);
        }
        let mut parent = &mut root;
        for name in &item.folders {
            parent = parent.children.entry(name).or_default();
        }
        parent.feeds.push(item);
    }
    let mut w = Writer::new_with_indent(Vec::new(), b' ', 2);
    w.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))
        .map_err(|_| Error::Malformed)?;
    let mut opml = BytesStart::new("opml");
    opml.push_attribute(("version", "2.0"));
    w.write_event(Event::Start(opml))
        .map_err(|_| Error::Malformed)?;
    w.write_event(Event::Start(BytesStart::new("body")))
        .map_err(|_| Error::Malformed)?;
    root.write(&mut w)?;
    for tag in ["body", "opml"] {
        w.write_event(Event::End(BytesEnd::new(tag)))
            .map_err(|_| Error::Malformed)?;
    }
    String::from_utf8(w.into_inner()).map_err(|_| Error::Malformed)
}
