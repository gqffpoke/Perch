use regex::RegexBuilder;
use std::collections::HashMap;

use super::{Comparison, Expr, Field, ParseError, Pattern, Text};
use crate::normalize;

// Bound work even when the same large saved search is referenced many times.
const MAX_BYTES: usize = 64 * 1024;
const MAX_DEPTH: usize = 24;
const MAX_REGEX: usize = 16;

pub(super) fn parse(
    source: &str,
    saved: Option<&HashMap<String, String>>,
) -> Result<Expr, ParseError> {
    let mut budget = Budget {
        bytes: MAX_BYTES,
        regex: MAX_REGEX,
    };
    parse_inner(source, saved, &mut budget, 0)
}

struct Budget {
    bytes: usize,
    regex: usize,
}

fn parse_inner(
    source: &str,
    saved: Option<&HashMap<String, String>>,
    budget: &mut Budget,
    depth: usize,
) -> Result<Expr, ParseError> {
    budget.bytes = budget
        .bytes
        .checked_sub(source.len())
        .ok_or_else(|| ParseError::at(0, "expanded query too long"))?;
    let mut parser = Parser {
        source,
        saved,
        cursor: 0,
        budget,
    };
    parser.space();
    if parser.end() {
        return Ok(Expr::All(Vec::new()));
    }
    let result = parser.disjunction(depth)?;
    parser.space();
    if !parser.end() {
        return Err(parser.error("unexpected closing parenthesis"));
    }
    Ok(result)
}

struct Parser<'a> {
    source: &'a str,
    cursor: usize,
    saved: Option<&'a HashMap<String, String>>,
    budget: &'a mut Budget,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.source[self.cursor..]
    }

    fn end(&self) -> bool {
        self.cursor == self.source.len()
    }

    fn error(&self, message: &'static str) -> ParseError {
        ParseError::at(self.cursor, message)
    }

    fn space(&mut self) {
        self.cursor = self.source.len() - self.rest().trim_start().len();
    }

    fn advance(&mut self) -> Option<char> {
        let head = self.rest().chars().next()?;
        self.cursor += head.len_utf8();
        Some(head)
    }

    fn keyword(&self, word: &str) -> bool {
        self.rest()
            .strip_prefix(word)
            .is_some_and(|rest| rest.chars().next().is_none_or(delimiter))
    }

    fn disjunction(&mut self, depth: usize) -> Result<Expr, ParseError> {
        let first = self.conjunction(depth)?;
        if !self.keyword("OR") {
            return Ok(first);
        }
        let mut parts = vec![first];
        while self.keyword("OR") {
            self.cursor += 2;
            parts.push(self.conjunction(depth)?);
        }
        Ok(Expr::Any(parts))
    }

    fn conjunction(&mut self, depth: usize) -> Result<Expr, ParseError> {
        let first = self.unary(depth)?;
        let mut terms = Vec::new();
        loop {
            self.space();
            if self.end() || self.rest().starts_with(')') || self.keyword("OR") {
                break;
            }
            if self.keyword("AND") {
                self.cursor += 3;
            }
            terms.push(self.unary(depth)?);
        }
        if terms.is_empty() {
            Ok(first)
        } else {
            terms.insert(0, first);
            Ok(Expr::All(terms))
        }
    }

    fn unary(&mut self, depth: usize) -> Result<Expr, ParseError> {
        self.space();
        if depth > MAX_DEPTH {
            return Err(self.error("nesting limit exceeded"));
        }
        if self.end() || self.rest().starts_with(')') || self.keyword("AND") || self.keyword("OR") {
            return Err(self.error("expected search term"));
        }
        if self.rest().starts_with('-') || self.keyword("NOT") {
            self.cursor += if self.rest().starts_with('-') { 1 } else { 3 };
            return Ok(Expr::Not(Box::new(self.unary(depth + 1)?)));
        }
        if self.rest().starts_with('(') {
            self.cursor += 1;
            let expr = self.disjunction(depth + 1)?;
            if !self.rest().starts_with(')') {
                return Err(self.error("missing closing parenthesis"));
            }
            self.cursor += 1;
            return Ok(expr);
        }
        self.predicate(depth)
    }

    fn predicate(&mut self, depth: usize) -> Result<Expr, ParseError> {
        let start = self.cursor;
        let head = self.rest();
        let mut field = "";
        if !head.starts_with(['"', '/']) {
            let len = head
                .find(|c: char| delimiter(c) || c == ':')
                .unwrap_or(head.len());
            let web_url = head[len..].starts_with("://")
                && (head[..len].eq_ignore_ascii_case("http")
                    || head[..len].eq_ignore_ascii_case("https"));
            if head[len..].starts_with(':') && !web_url {
                if len == 0 {
                    return Err(self.error("empty field name"));
                }
                field = &head[..len];
                self.cursor += len + 1;
            }
        }
        let at = self.cursor;
        let regex = self.rest().starts_with('/');
        let value = if regex {
            self.quoted('/')?
        } else if self.rest().starts_with('"') {
            self.quoted('"')?
        } else {
            let rest = self.rest();
            let len = rest.find(delimiter).unwrap_or(rest.len());
            if rest[..len].contains('"') {
                return Err(self.error("quote the entire value"));
            }
            self.cursor += len;
            rest[..len].to_owned()
        };
        if value.is_empty() {
            return Err(ParseError::at(at, "empty field value"));
        }
        let insensitive = regex && self.rest().starts_with('i');
        if insensitive {
            self.cursor += 1;
        }
        if !self.rest().chars().next().is_none_or(delimiter) {
            return Err(self.error("expected whitespace or parenthesis"));
        }
        if !regex {
            match field {
                "search" => {
                    let saved = self.saved.ok_or_else(|| {
                        ParseError::at(
                            start,
                            "saved references are only valid in interactive searches",
                        )
                    })?;
                    let text = saved
                        .get(&value)
                        .ok_or_else(|| ParseError::at(at, "unknown saved search"))?;
                    return parse_inner(text, None, self.budget, depth + 1)
                        .map_err(|_| ParseError::at(at, "invalid saved search"));
                }
                "is" | "has" => {
                    let kind = flag(field, &value)
                        .ok_or_else(|| ParseError::at(at, "unknown state or attribute"))?;
                    return Ok(Expr::Check(kind));
                }
                "score" | "published" | "updated" | "fetched" | "read" => {
                    let kind = match field {
                        "score" => Field::Score,
                        "published" => Field::Published,
                        "updated" => Field::Updated,
                        "fetched" => Field::Fetched,
                        _ => Field::ReadAt,
                    };
                    let cmp = Comparison::parse(&value, kind == Field::Score)
                        .ok_or_else(|| ParseError::at(at, "invalid comparison or range"))?;
                    return Ok(Expr::Compare(kind, cmp));
                }
                _ => {}
            }
        }
        let field = match field {
            "" => Text::Default,
            "title" => Text::Title,
            "summary" => Text::Summary,
            "body" => Text::Body,
            "author" => Text::Author,
            "url" => Text::Url,
            "domain" => Text::Domain,
            "feed" => Text::Feed,
            "folder" => Text::Folder,
            "feedtag" => Text::FeedTag,
            "tag" => Text::Tag,
            _ => return Err(ParseError::at(start, "expected a valid text field")),
        };
        let pattern = if regex {
            self.budget.regex = self
                .budget
                .regex
                .checked_sub(1)
                .ok_or_else(|| ParseError::at(at, "too many regular expressions"))?;
            let re = RegexBuilder::new(&value)
                .case_insensitive(insensitive)
                .size_limit(2 * 1024 * 1024)
                .dfa_size_limit(256 * 1024)
                .nest_limit(64)
                .build()
                .map_err(|_| ParseError::at(at, "invalid or oversized regular expression"))?;
            Pattern::Regex(re)
        } else {
            let mut literal = normalize(&value);
            // The URL parser stores Unicode domain names as ASCII IDNA labels.
            // Apply the same conversion once per query, never once per article.
            if field == Text::Domain {
                if let Ok(host) = url::Host::parse(&literal) {
                    literal = host.to_string();
                }
                if literal.ends_with('.') {
                    literal.pop();
                }
            }
            Pattern::Literal(literal)
        };
        Ok(Expr::Text(field, pattern))
    }

    fn quoted(&mut self, end: char) -> Result<String, ParseError> {
        let start = self.cursor;
        self.cursor += 1; // both delimiters are ASCII
        let mut value = String::new();
        while let Some(c) = self.advance() {
            if c == end {
                return Ok(value);
            }
            if c == '\\' {
                let Some(escaped) = self.advance() else {
                    break;
                };
                if end == '/' && escaped != '/' {
                    // Regex syntax owns its own escapes.
                    value.push('\\');
                } else if end == '"' && !matches!(escaped, '"' | '\\') {
                    return Err(self.error("unsupported quoted escape"));
                }
                value.push(escaped);
            } else {
                value.push(c);
            }
        }
        Err(ParseError::at(
            start,
            "unterminated phrase or regular expression",
        ))
    }
}

fn delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')')
}

fn flag(field: &str, value: &str) -> Option<Field> {
    Some(match (field, value) {
        ("is", "read") => Field::Read,
        ("is", "unread") => Field::Unread,
        ("is", "starred") => Field::Starred,
        ("is", "read_later" | "read-later" | "later") => Field::Later,
        ("is", "hidden") => Field::Hidden,
        ("is", "archived") => Field::Archived,
        ("is", "updated" | "unconfirmed") => Field::Unconfirmed,
        ("has", "image") => Field::Image,
        ("has", "attachment") => Field::Attachment,
        ("has", "link") => Field::Link,
        ("has", "tag") => Field::Tag,
        ("has", "body") => Field::Body,
        ("has", "summary") => Field::Summary,
        _ => return None,
    })
}
