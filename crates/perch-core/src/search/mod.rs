//! Literal, explicitly regular-expression, boolean and calendar predicates.
//! The tree is immutable and contains compiled regexes, not executable SQL.
mod parser;
mod time;

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{cell::OnceCell, collections::HashMap, str::FromStr};
use thiserror::Error;
use url::Url;

use crate::normalize;
pub use time::Clock;
use time::Comparison;

/// One delivery joined to its article state. All timestamps are UTC milliseconds.
/// Omit restricted body and summary text from persistence **and** durable indices.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Document {
    /// Feed entry title.
    pub title: String,
    /// Searchable main text.
    pub body: String,
    /// Searchable excerpt.
    pub summary: String,
    /// Original author name.
    pub author: String,
    /// Article link; never a secret subscription URL.
    pub url: String,
    /// Display name of this subscription.
    pub feed: String,
    /// Slash-separated ancestor path.
    pub folder: String,
    /// Effective article tags.
    pub tags: Vec<String>,
    /// Effective subscription tags.
    pub feed_tags: Vec<String>,
    /// Read timestamp or none for unread.
    pub read_at: Option<i64>,
    /// Publication timestamp when supplied.
    pub published: Option<i64>,
    /// First acquisition.
    pub fetched: i64,
    /// Last substantive update.
    pub updated: i64,
    /// Star independent of read state.
    pub starred: bool,
    /// Saved for later.
    pub read_later: bool,
    /// Excluded from normal views.
    pub hidden: bool,
    /// Delivery belongs to an unsubscribed feed.
    pub archived: bool,
    /// Current revision has not been acknowledged.
    pub unconfirmed: bool,
    /// This delivery references an image.
    pub has_image: bool,
    /// This delivery references an attachment.
    pub has_attachment: bool,
    /// Links are available even if the canonical URL is absent.
    pub has_link: bool,
    /// Effective score for search; raw feed score for rule evaluation.
    pub score: i32,
}

/// A displayable text field whose matches can be marked in the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayField {
    /// The article or entry title.
    Title,
    /// The short excerpt.
    Summary,
    /// The full article text.
    Body,
}
impl DisplayField {
    fn ast(self) -> Text {
        match self {
            Self::Title => Text::Title,
            Self::Summary => Text::Summary,
            Self::Body => Text::Body,
        }
    }
}
/// Positive text expressions useful for presentation; not a search predicate.
/// Offsets are byte ranges, relative to the respective input string.
#[derive(Debug, Clone, Default)]
pub struct DisplayMatches {
    terms: Vec<(Text, Pattern)>,
}
/// Copy-free offsets into the supplied display strings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayRanges {
    /// Zero-based half-open byte offsets into the original text (regex).
    pub raw: Vec<(usize, usize)>,
    /// Zero-based half-open byte offsets into the normalized text (literals).
    pub folded: Vec<(usize, usize)>,
}
impl DisplayMatches {
    /// Return at most 64 original regex and 64 normalized literal ranges.
    /// A renderer should map normalized ranges back to original graphemes.
    ///
    /// ~~~
    /// use perch_core::{DisplayField, Query};
    /// let matches=Query::parse("title:Rust").unwrap().display_matches();
    /// assert_eq!(matches.ranges(DisplayField::Title,"Rust","rust").folded,vec![(0,4)]);
    /// ~~~
    pub fn ranges(&self, field: DisplayField, original: &str, normalized: &str) -> DisplayRanges {
        let mut raw = Vec::new();
        let mut folded = Vec::new();
        for (text, pattern) in &self.terms {
            if *text != Text::Default && *text != field.ast() {
                continue;
            }
            match pattern {
                Pattern::Literal(lit) if !lit.is_empty() => {
                    folded.extend(
                        normalized
                            .match_indices(lit)
                            .take(64usize.saturating_sub(folded.len()))
                            .map(|(i, s)| (i, i + s.len())),
                    );
                }
                Pattern::Regex(re) => {
                    raw.extend(
                        re.find_iter(original)
                            .filter(|hit| !hit.is_empty())
                            .take(64usize.saturating_sub(raw.len()))
                            .map(|hit| (hit.start(), hit.end())),
                    );
                }
                _ => {}
            }
        }
        DisplayRanges { raw, folded }
    }
    /// True if no eligible literal or regular expression was collected.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

/// Diagnostic safe to show without echoing a potentially sensitive query.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("search error at byte {position}: {message}")]
pub struct ParseError {
    /// Zero-based UTF-8 offset into the submitted expression.
    pub position: usize,
    /// Short English explanation.
    pub message: &'static str,
}

impl ParseError {
    fn at(position: usize, message: &'static str) -> Self {
        Self { position, message }
    }
}

const COMPLETIONS: &[&str] = &[
    "title:",
    "body:",
    "summary:",
    "author:",
    "url:",
    "domain:",
    "feed:",
    "folder:",
    "feedtag:",
    "tag:",
    "is:unread",
    "is:read",
    "is:starred",
    "is:read_later",
    "is:hidden",
    "is:archived",
    "is:updated",
    "score:",
    "has:attachment",
    "has:image",
    "has:link",
    "has:body",
    "has:summary",
    "has:tag",
    "published:",
    "fetched:",
    "updated:",
    "read:",
    "search:",
    "AND",
    "OR",
    "NOT",
];

/// Completion options for a single partially typed token.
///
/// ```
/// assert_eq!(perch_core::completions("is:un"), vec!["is:unread"]);
/// ```
pub fn completions(prefix: &str) -> Vec<&'static str> {
    COMPLETIONS
        .iter()
        .copied()
        .filter(|s| s.starts_with(prefix))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Text {
    Default,
    Title,
    Summary,
    Body,
    Author,
    Url,
    Domain,
    Feed,
    Folder,
    FeedTag,
    Tag,
}

#[derive(Debug, Clone)]
enum Pattern {
    Literal(String),
    Regex(Regex),
}

impl Pattern {
    fn contains(&self, text: &str, normalized: impl FnOnce() -> String) -> bool {
        match self {
            Self::Literal(term) => normalized().contains(term),
            Self::Regex(regex) => regex.is_match(text),
        }
    }

    fn exact(&self, value: &str) -> bool {
        match self {
            Self::Literal(term) => normalize(value) == *term,
            Self::Regex(regex) => regex.is_match(value),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Read,
    Unread,
    Starred,
    Later,
    Hidden,
    Archived,
    Unconfirmed,
    Attachment,
    Image,
    Link,
    Body,
    Summary,
    Tag,
    Published,
    Fetched,
    Updated,
    ReadAt,
    Score,
}

#[derive(Debug, Clone)]
enum Expr {
    All(Vec<Expr>),
    Any(Vec<Expr>),
    Not(Box<Expr>),
    Text(Text, Pattern),
    Check(Field),
    Compare(Field, Comparison),
}

/// Lazily normalize long fields once per delivery, not once per rule.
/// For ordinary searches `raw` and `state` refer to the same document.
pub(crate) struct Candidate<'a> {
    raw: &'a Document,
    state: &'a Document,
    normalized: bool,
    cache: [OnceCell<String>; 3],
}

impl<'a> Candidate<'a> {
    pub(crate) fn new(raw: &'a Document, state: &'a Document) -> Self {
        Self {
            raw,
            state,
            normalized: false,
            cache: Default::default(),
        }
    }

    fn matches_field(&self, field: Text, pattern: &Pattern) -> bool {
        let raw = self.raw;
        let (slot, value) = match field {
            Text::Default => {
                return [Text::Title, Text::Summary, Text::Body]
                    .into_iter()
                    .any(|field| self.matches_field(field, pattern));
            }
            Text::Title => (0, &raw.title),
            Text::Summary => (1, &raw.summary),
            Text::Body => (2, &raw.body),
            Text::Author => return pattern.contains(&raw.author, || normalize(&raw.author)),
            Text::Url => return pattern.contains(&raw.url, || normalize(&raw.url)),
            Text::Domain => {
                return Url::parse(&raw.url).ok().is_some_and(|url| {
                    url.host_str().is_some_and(|host| match pattern {
                        Pattern::Literal(term) => {
                            let host = host.strip_suffix('.').unwrap_or(host);
                            host == term
                                || (url.domain().is_some()
                                    && host.strip_suffix(term).is_some_and(|s| s.ends_with('.')))
                        }
                        Pattern::Regex(regex) => regex.is_match(host),
                    })
                });
            }
            Text::Feed => return pattern.contains(&raw.feed, || normalize(&raw.feed)),
            Text::Folder => {
                return match pattern {
                    Pattern::Literal(term) => normalize(&raw.folder)
                        .strip_prefix(term)
                        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/')),
                    Pattern::Regex(regex) => regex.is_match(&raw.folder),
                };
            }
            Text::FeedTag => return raw.feed_tags.iter().any(|tag| pattern.exact(tag)),
            Text::Tag => return self.state.tags.iter().any(|tag| pattern.exact(tag)),
        };
        match pattern {
            Pattern::Regex(re) => re.is_match(value),
            Pattern::Literal(lit) if self.normalized => value.contains(lit),
            Pattern::Literal(lit) => self.cache[slot]
                .get_or_init(|| normalize(value))
                .contains(lit),
        }
    }

    fn check(&self, field: Field) -> bool {
        match field {
            Field::Read => self.state.read_at.is_some(),
            Field::Unread => self.state.read_at.is_none(),
            Field::Starred => self.state.starred,
            Field::Later => self.state.read_later,
            Field::Hidden => self.state.hidden,
            Field::Archived => self.raw.archived,
            Field::Unconfirmed => self.state.unconfirmed,
            Field::Attachment => self.raw.has_attachment,
            Field::Image => self.raw.has_image,
            Field::Link => self.raw.has_link || !self.raw.url.is_empty(),
            Field::Body => !self.raw.body.is_empty(),
            Field::Summary => !self.raw.summary.is_empty(),
            Field::Tag => !self.state.tags.is_empty(),
            Field::Published | Field::Fetched | Field::Updated | Field::ReadAt | Field::Score => {
                false
            }
        }
    }

    fn number(&self, field: Field) -> Option<i64> {
        match field {
            Field::Published => self.raw.published,
            Field::Fetched => Some(self.raw.fetched),
            Field::Updated => Some(self.raw.updated),
            Field::ReadAt => self.state.read_at,
            Field::Score => Some(i64::from(self.state.score)),
            _ => None,
        }
    }
}

impl Expr {
    fn matches(&self, doc: &Candidate<'_>, clock: Clock) -> bool {
        match self {
            Self::All(terms) => terms.iter().all(|t| t.matches(doc, clock)),
            Self::Any(terms) => terms.iter().any(|t| t.matches(doc, clock)),
            Self::Not(expr) => !expr.matches(doc, clock),
            Self::Text(field, pattern) => doc.matches_field(*field, pattern),
            Self::Check(field) => doc.check(*field),
            Self::Compare(field, cmp) => doc.number(*field).is_some_and(|v| cmp.accepts(v, clock)),
        }
    }

    // Saved-item scopes include retained articles from archived subscriptions.
    // A negation or an unrelated OR branch must not expose ordinary archives.
    fn requires_saved(&self) -> bool {
        match self {
            Self::All(items) => items.iter().any(Self::requires_saved),
            Self::Any(items) => items.iter().all(Self::requires_saved),
            Self::Check(Field::Starred | Field::Later) => true,
            _ => false,
        }
    }

    fn visit(&self, f: &mut impl FnMut(&Self)) {
        match self {
            Self::All(items) | Self::Any(items) => items.iter().for_each(|s| s.visit(f)),
            Self::Not(child) => child.visit(f),
            atom => f(atom),
        }
    }

    fn title_preview(&mut self) {
        match self {
            Self::All(items) | Self::Any(items) => items.iter_mut().for_each(Self::title_preview),
            Self::Not(child) => child.title_preview(),
            Self::Text(field @ Text::Default, Pattern::Literal(lit))
                if lit.chars().count() == 1 =>
            {
                *field = Text::Title
            }
            _ => {}
        }
    }

    fn mandatory<'a>(&'a self, visitor: &mut impl FnMut(&'a Self)) {
        match self {
            Self::All(items) => items.iter().for_each(|s| s.mandatory(visitor)),
            // Neither OR branches nor negated terms guarantee a positive hit.
            Self::Any(_) | Self::Not(_) => {}
            atom => visitor(atom),
        }
    }
}

/// Parsed search condition. Regex patterns are compiled once with bounded resources.
/// Empty search matches every delivery; rule conditions must be nonempty.
#[derive(Debug, Clone)]
pub struct Query {
    expr: Expr,
    hidden: bool,
    archived: bool,
    regex: bool,
}

impl Query {
    /// Parse a self-contained expression suitable for a saved search or rule.
    ///
    /// # Errors
    /// Returns a positioned diagnostic for invalid syntax, unknown fields, invalid
    /// dates, excessively deep expressions, or references to saved searches.
    pub fn parse(source: &str) -> Result<Self, ParseError> {
        Self::build(source, None)
    }

    /// Parse an interactive expression, looking up `search:id` in the supplied map.
    /// The referenced expression is one AST node, not textual interpolation.
    ///
    /// # Errors
    /// As for [Self::parse], including missing or invalid saved searches.
    pub fn parse_with(source: &str, saved: &HashMap<String, String>) -> Result<Self, ParseError> {
        Self::build(source, Some(saved))
    }

    fn build(source: &str, saved: Option<&HashMap<String, String>>) -> Result<Self, ParseError> {
        let expr = parser::parse(source, saved)?;
        let mut query = Self {
            archived: expr.requires_saved(),
            expr,
            hidden: false,
            regex: false,
        };
        query.expr.visit(&mut |atom| match atom {
            Expr::Check(Field::Hidden) => query.hidden = true,
            Expr::Check(Field::Archived) => query.archived = true,
            Expr::Text(_, Pattern::Regex(_)) => query.regex = true,
            _ => {}
        });
        Ok(query)
    }

    /// Whether hidden articles were mentioned explicitly.
    pub fn includes_hidden(&self) -> bool {
        self.hidden
    }

    /// Whether results may include former subscriptions (also in Starred and Read Later).
    pub fn includes_archived(&self) -> bool {
        self.archived
    }

    /// True if any term needs the original, case-preserving text.
    pub fn has_regex(&self) -> bool {
        self.regex
    }

    /// Return a copy optimized for incremental input. Only unqualified one-character
    /// literals become title-only; pressing Enter should run the original.
    pub fn title_preview(&self) -> Self {
        let mut preview = self.clone();
        preview.expr.title_preview();
        preview
    }

    /// Mandatory, normalized title/body/summary literals for candidate selection.
    /// Indices may drop these predicates only after a full expression recheck.
    pub fn required_literals(&self) -> Vec<&str> {
        self.required_text_fields()
            .into_iter()
            .map(|(_, lit)| lit)
            .collect()
    }

    /// Positive mandatory literals keyed by field: title, summary, body, or any
    /// (any one of the three). These hints are not a substitute for a full match.
    pub fn required_text_fields(&self) -> Vec<(&'static str, &str)> {
        let mut out = Vec::new();
        self.expr.mandatory(&mut |atom| {
            if let Expr::Text(field, Pattern::Literal(s)) = atom {
                let name = match field {
                    Text::Default => "any",
                    Text::Title => "title",
                    Text::Body => "body",
                    Text::Summary => "summary",
                    _ => return,
                };
                out.push((name, s.as_str()));
            }
        });
        out
    }

    /// Canonical positive article state predicates required by every match.
    /// This deliberately excludes all OR branches, negation and `has:` checks.
    pub fn required_flags(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        self.expr.mandatory(&mut |atom| {
            let flag = match atom {
                Expr::Check(Field::Read) => "is:read",
                Expr::Check(Field::Unread) => "is:unread",
                Expr::Check(Field::Starred) => "is:starred",
                Expr::Check(Field::Later) => "is:read_later",
                Expr::Check(Field::Hidden) => "is:hidden",
                Expr::Check(Field::Archived) => "is:archived",
                Expr::Check(Field::Unconfirmed) => "is:updated",
                _ => return,
            };
            if !out.contains(&flag) {
                out.push(flag);
            }
        });
        out
    }

    /// The normalized literal when the entire expression is one folder scope.
    pub fn exact_folder(&self) -> Option<&str> {
        if let Expr::Text(Text::Folder, Pattern::Literal(path)) = &self.expr {
            Some(path)
        } else {
            None
        }
    }

    /// Normalized literal folders required by every matching delivery.
    /// Regex, negation and OR branches are not safe pushdown hints.
    pub fn required_folders(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.expr.mandatory(&mut |atom| {
            if let Expr::Text(Text::Folder, Pattern::Literal(folder)) = atom {
                let path = folder.as_str();
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        });
        out
    }

    /// Exact, normalized article tags required by every match.
    /// Regex, feed tags, negation and OR branches are not safe index hints.
    pub fn required_tags(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.expr.mandatory(&mut |atom| {
            if let Expr::Text(Text::Tag, Pattern::Literal(tag)) = atom {
                out.push(tag.as_str());
            }
        });
        out
    }

    /// Whether matching may need the body, summary, or attachment projection.
    /// Unlike index hints this traverses all branches, including negation and OR.
    pub fn requires_content(&self) -> bool {
        let mut required = false;
        self.expr.visit(&mut |atom| {
            required |= matches!(
                atom,
                Expr::Text(Text::Default | Text::Body | Text::Summary, _)
                    | Expr::Check(
                        Field::Body
                            | Field::Summary
                            | Field::Attachment
                            | Field::Image
                            | Field::Link
                    )
            );
        });
        required
    }

    /// Evaluate without implicit visibility filters, using the local time zone.
    pub fn matches(&self, source: &Document, now_ms: i64) -> bool {
        self.matches_at(source, &Clock::local(now_ms))
    }

    /// Evaluate all terms against this one delivery with a fixed clock.
    pub fn matches_at(&self, source: &Document, clock: &Clock) -> bool {
        self.test(&Candidate::new(source, source), *clock)
    }

    pub(crate) fn test(&self, source: &Candidate<'_>, clock: Clock) -> bool {
        self.expr.matches(source, clock)
    }

    /// Evaluate a projection with title, summary and body normalized in advance.
    /// Use [Self::matches] instead for regex queries on original text.
    pub fn matches_normalized(&self, source: &Document, now_ms: i64) -> bool {
        let mut candidate = Candidate::new(source, source);
        candidate.normalized = true;
        self.test(&candidate, Clock::local(now_ms))
    }

    /// Evaluate with implicit hidden/archive exclusions enabled.
    pub fn visible(&self, source: &Document, now_ms: i64) -> bool {
        self.visible_at(source, &Clock::local(now_ms))
    }

    /// As [Self::visible] using a specific time zone.
    pub fn visible_at(&self, source: &Document, clock: &Clock) -> bool {
        (!source.hidden || self.hidden)
            && (!source.archived || self.archived)
            && self.matches_at(source, clock)
    }

    /// Presentation candidates when the caller has only projected field data.
    /// Always check an exact matching-field hint before displaying results.
    /// Negated terms are not returned.
    pub fn display_matches(&self) -> DisplayMatches {
        let mut out = DisplayMatches::default();
        self.expr.display_terms(None, &mut out);
        out
    }

    /// Presentation candidates from matching branches for this exact delivery.
    /// Apply the result to displayed text, not HTML markup or query semantics.
    pub fn display_matches_at(&self, source: &Document, clock: &Clock) -> DisplayMatches {
        let mut out = DisplayMatches::default();
        let doc = Candidate::new(source, source);
        if self.test(&doc, *clock) {
            self.expr.display_terms(Some((&doc, *clock)), &mut out);
        }
        out
    }

    /// Return matching text field names in first encounter order, without duplicates.
    /// No matched text is retained. Pure state/negative queries can return an empty list.
    pub fn match_fields(&self, source: &Document, now_ms: i64) -> Vec<&'static str> {
        self.match_fields_at(source, &Clock::local(now_ms))
    }

    /// Like [Self::match_fields] with the same clock and zone used to select results.
    pub fn match_fields_at(&self, source: &Document, clock: &Clock) -> Vec<&'static str> {
        let doc = Candidate::new(source, source);
        let clock = *clock;
        let mut result = Vec::new();
        if self.test(&doc, clock) {
            self.expr.reasons(&doc, clock, &mut result);
        }
        result
    }
}

impl Expr {
    fn display_terms(&self, source: Option<(&Candidate<'_>, Clock)>, out: &mut DisplayMatches) {
        if out.terms.len() >= 64 {
            return;
        }
        match self {
            Self::All(terms) | Self::Any(terms) => {
                for child in terms {
                    if source.is_none_or(|(d, c)| child.matches(d, c)) {
                        child.display_terms(source, out);
                    }
                }
            }
            Self::Text(field @ (Text::Default | Text::Title | Text::Summary | Text::Body), p) => {
                out.terms.push((*field, p.clone()))
            }
            _ => {}
        }
    }
    fn reasons(&self, doc: &Candidate<'_>, clock: Clock, out: &mut Vec<&'static str>) {
        match self {
            Self::All(terms) | Self::Any(terms) => {
                for child in terms {
                    if child.matches(doc, clock) {
                        child.reasons(doc, clock, out);
                    }
                }
            }
            Self::Text(field, pattern) => {
                for (item, label) in [
                    (Text::Title, "title"),
                    (Text::Summary, "summary"),
                    (Text::Body, "body"),
                    (Text::Author, "author"),
                    (Text::Url, "url"),
                    (Text::Domain, "domain"),
                    (Text::Feed, "feed"),
                    (Text::Folder, "folder"),
                    (Text::FeedTag, "feedtag"),
                    (Text::Tag, "tag"),
                ] {
                    let covers = *field == item
                        || (*field == Text::Default
                            && matches!(item, Text::Title | Text::Summary | Text::Body));
                    if covers && !out.contains(&label) && doc.matches_field(item, pattern) {
                        out.push(label);
                    }
                }
            }
            _ => {}
        }
    }
}

impl FromStr for Query {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}
