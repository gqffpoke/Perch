//! Convert untrusted input once on a worker. No terminal escapes or live assets.
//! DOM traversal is iterative: nested web markup must not grow the Rust stack.
use crate::Article;
use ego_tree::iter::Edge;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use scraper::{Html, Node};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use url::Url;

pub(crate) fn clean(input: &str) -> String {
    input
        .chars()
        .filter_map(|ch| match ch {
            '\r' | '\n' | '\t' => Some(' '),
            '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// Slice on display-cell boundaries, never in the middle of a grapheme.
pub(crate) fn clip(s: &str, left: usize, width: usize) -> &str {
    let mut at = 0;
    let mut begin = None;
    let mut end = 0;
    for (idx, cluster) in s.grapheme_indices(true) {
        let next = at + cluster.width();
        if next > left.saturating_add(width) {
            break;
        }
        if at >= left {
            begin.get_or_insert(idx);
            end = idx + cluster.len();
        }
        at = next;
    }
    &s[begin.unwrap_or(end)..end]
}

#[derive(Clone, Debug)]
pub(crate) struct Link {
    pub url: String,
    pub image: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Document {
    blocks: Vec<Block>,
    pub links: Vec<Link>,
}

#[derive(Debug, Default)]
struct Block {
    text: String,
    spans: Vec<(usize, Style)>,
    code: bool,
}
impl Block {
    fn push(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        let end = self.text.len();
        if let Some(last) = self.spans.last_mut()
            && last.1 == style
        {
            last.0 = end;
        } else {
            self.spans.push((end, style));
        }
    }
    fn slice(&self, start: usize, end: usize) -> Line<'static> {
        let mut line = Line::default();
        let first = self.spans.partition_point(|(to, _)| *to <= start);
        let mut from = start;
        for &(next, style) in &self.spans[first..] {
            let to = next.min(end);
            if to > from {
                line.push_span(Span::styled(self.text[from..to].to_owned(), style));
            }
            if to == end {
                break;
            }
            from = to;
        }
        line
    }
}

/// Visible row and display column in the laid-out document.
pub(crate) type TextPoint = (usize, usize);

#[derive(Debug, Default)]
pub(crate) struct Layout {
    width: usize,
    parts: Vec<(usize, usize, usize)>,
    /// Byte offset inside a partially wrapped block, always on a grapheme.
    cursor: usize,
    next: usize,
}
impl Layout {
    pub fn ensure(&mut self, doc: &Document, width: usize, until: usize) {
        let width = width.max(1);
        if self.width != width {
            self.parts.clear();
            self.cursor = 0;
            self.next = 0;
            self.width = width;
        }
        while self.next < doc.blocks.len() && self.parts.len() < until {
            let block = &doc.blocks[self.next];
            let text = &block.text;
            let start = self.cursor;
            let mut end = text.len();
            if !block.code {
                let mut cols = 0;
                let mut word = None;
                for (i, cluster) in text[start..].grapheme_indices(true) {
                    let width_here = cluster.width();
                    let at = start + i;
                    if cols != 0 && cols + width_here > width {
                        // Break before a word rather than cutting Latin text.
                        // Keep full-width scripts and long URLs readable by
                        // falling back to a grapheme boundary.
                        end = if cluster.is_ascii() && !cluster.trim().is_empty() {
                            word.unwrap_or(at)
                        } else {
                            at
                        };
                        break;
                    }
                    if cluster.trim().is_empty() || width_here == 2 {
                        word = Some(at + cluster.len());
                    }
                    cols += width_here;
                }
            }
            self.parts.push((self.next, start, end));
            self.cursor = end;
            if end >= text.len() {
                self.cursor = 0;
                self.next += 1;
            }
        }
    }
    pub fn len(&self) -> usize {
        self.parts.len()
    }
    pub fn lines(
        &self,
        doc: &Document,
        top: usize,
        height: usize,
        x: usize,
        find: (&str, Style),
        selected: Option<(TextPoint, TextPoint)>,
    ) -> Vec<Line<'static>> {
        let (needle, style) = find;
        self.parts
            .iter()
            .enumerate()
            .skip(top)
            .take(height)
            .map(|(n, &(idx, s, e))| {
                let block = &doc.blocks[idx];
                let (start, end) = if block.code {
                    let visible = clip(&block.text, x, self.width);
                    let start = visible.as_ptr() as usize - block.text.as_ptr() as usize;
                    (start, start + visible.len())
                } else {
                    (s, e)
                };
                let mut line = if needle.is_empty() {
                    block.slice(start, end)
                } else {
                    let visible = &block.text[start..end];
                    let mut line = Line::default();
                    let mut cursor = start;
                    for (a, b) in crate::highlights::literal_spans(visible, needle) {
                        for span in block.slice(cursor, start + a).spans {
                            line.push_span(span);
                        }
                        for span in block.slice(start + a, start + b).spans {
                            line.push_span(span.patch_style(style));
                        }
                        cursor = start + b;
                    }
                    for span in block.slice(cursor, end).spans {
                        line.push_span(span);
                    }
                    line
                };
                if selected.is_some_and(|(lo, hi)| n >= lo.0 && n <= hi.0) {
                    line = line.style(Style::new().add_modifier(Modifier::REVERSED));
                }
                line
            })
            .collect()
    }

    pub fn find(&self, doc: &Document, needle: &str, start: usize, reverse: bool) -> Option<usize> {
        let needle = perch_core::normalize(needle);
        if needle.is_empty() {
            return None;
        }
        let len = self.parts.len();
        (0..len)
            .map(|i| {
                if reverse {
                    (start + len - i % len) % len
                } else {
                    (start + i) % len
                }
            })
            .find(|&i| {
                let (b, s, e) = self.parts[i];
                let block = &doc.blocks[b].text;
                // Include a match beginning on this line and crossing a soft wrap.
                let tail = block[s..]
                    .char_indices()
                    .take_while(|(p, _)| *p < e - s)
                    .last()
                    .map_or(0, |(p, c)| p + c.len_utf8());
                let extra = block[e..]
                    .chars()
                    .take(needle.chars().count().saturating_sub(1))
                    .collect::<String>();
                let boundary = perch_core::normalize(&block[s..s + tail]).len();
                let text = perch_core::normalize(&format!("{}{extra}", &block[s..s + tail]));
                text.find(&needle).is_some_and(|p| p < boundary)
            })
    }
    pub fn copy_range(
        &self,
        doc: &Document,
        first: TextPoint,
        last: TextPoint,
        code_x: usize,
    ) -> String {
        self.parts
            .iter()
            .enumerate()
            .skip(first.0)
            .take(last.0 - first.0 + 1)
            .map(|(i, &(b, s, e))| {
                let block = &doc.blocks[b];
                let text = &block.text[s..e];
                let base = if block.code { code_x } else { 0 };
                let left = if i == first.0 {
                    base.saturating_add(first.1)
                } else {
                    base
                };
                let right = if i == last.0 {
                    base.saturating_add(last.1 + 1)
                } else {
                    base.saturating_add(self.width)
                };
                let mut cols = 0;
                let mut start = None;
                let mut stop = 0;
                for (p, g) in text.grapheme_indices(true) {
                    let end = cols + g.width();
                    if cols >= right {
                        break;
                    }
                    if end > left {
                        start.get_or_insert(p);
                        stop = p + g.len();
                    }
                    cols = end;
                }
                &text[start.unwrap_or(stop)..stop]
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[cfg(test)]
    pub fn copy(&self, doc: &Document, first: usize, last: usize) -> String {
        self.parts
            .iter()
            .take(last.saturating_add(1))
            .skip(first)
            .map(|&(b, s, e)| &doc.blocks[b].text[s..e])
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Default)]
struct Builder {
    doc: Document,
    current: Block,
    space: bool,
    emphasis: Style,
    stack: Vec<(Style, Option<usize>)>,
    lists: Vec<Option<u64>>,
}
fn http(base: Option<&Url>, raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok().or_else(|| base?.join(raw).ok())?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}
impl Builder {
    fn end(&mut self) {
        if !self.current.text.is_empty() {
            self.doc.blocks.push(std::mem::take(&mut self.current));
        }
        self.space = false;
    }
    fn words(&mut self, raw: &str) {
        if raw.starts_with(char::is_whitespace) {
            self.space = true;
        }
        for part in raw.split_whitespace() {
            if self.space && !self.current.text.is_empty() {
                self.current.push(" ", self.emphasis);
            }
            self.current.push(&clean(part), self.emphasis);
            self.space = true;
        }
        if !raw.is_empty() {
            self.space = raw.ends_with(char::is_whitespace);
        }
    }
    fn special(&mut self, text: &str) {
        self.current.push(
            text,
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        );
    }
    fn link(&mut self, base: Option<&Url>, url: Option<&str>, image: bool) -> Option<usize> {
        let url = http(base, url?)?;
        self.doc.links.push(Link { url, image });
        Some(self.doc.links.len())
    }
    fn code(&mut self, raw: &str, syntax: Option<&str>, highlight: bool) {
        self.end();
        let text = raw
            .lines()
            .map(|l| clean(&l.replace('\t', "    ")))
            .collect::<Vec<_>>();
        #[cfg(feature = "syntax-highlighting")]
        if let Some(language) = syntax
            && highlight
            && text.len() <= 2000
            && text.iter().all(|l| l.len() < 4096)
            && let Some(blocks) = highlighted(&text, language)
        {
            self.doc.blocks.extend(blocks);
            return;
        }
        #[cfg(not(feature = "syntax-highlighting"))]
        let _ = (syntax, highlight);
        for line in text {
            let mut b = Block {
                code: true,
                ..Default::default()
            };
            b.push(&line, Style::new().fg(Color::Green));
            self.doc.blocks.push(b);
        }
    }
}
#[cfg(feature = "syntax-highlighting")]
fn highlighted(text: &[String], language: &str) -> Option<Vec<Block>> {
    use std::sync::OnceLock;
    use syntect::{easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet};
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    let set = SET.get_or_init(SyntaxSet::load_defaults_nonewlines);
    let theme = THEMES
        .get_or_init(ThemeSet::load_defaults)
        .themes
        .get("base16-ocean.dark")?;
    let mut h = HighlightLines::new(set.find_syntax_by_token(language)?, theme);
    let mut blocks = Vec::with_capacity(text.len());
    for line in text {
        let mut b = Block {
            code: true,
            ..Default::default()
        };
        for (style, part) in h.highlight_line(line, set).ok()? {
            let c = style.foreground;
            b.push(part, Style::new().fg(Color::Rgb(c.r, c.g, c.b)));
        }
        blocks.push(b);
    }
    Some(blocks)
}
impl Document {
    pub fn parse(a: &Article, highlight: bool) -> Self {
        let mut b = Builder::default();
        if !a.html {
            for line in a.body.lines() {
                let mut block = Block::default();
                block.push(&clean(line), Style::default());
                b.doc.blocks.push(block);
            }
            return b.doc;
        }
        let base = Url::parse(&a.url).ok();
        let html = Html::parse_fragment(&a.body);
        let mut skip = None;
        for edge in html.tree.root().traverse() {
            if let Some(ignored) = skip {
                if let Edge::Close(node) = edge
                    && node.id() == ignored
                {
                    skip = None;
                }
                continue;
            }
            match edge {
                Edge::Open(node) => match node.value() {
                    Node::Text(text) => b.words(text),
                    Node::Element(e) => {
                        let name = e.name();
                        if matches!(
                            name,
                            "head"
                                | "script"
                                | "style"
                                | "iframe"
                                | "object"
                                | "noscript"
                                | "svg"
                                | "template"
                        ) || e.attr("hidden").is_some()
                        {
                            skip = Some(node.id());
                            continue;
                        }
                        if name == "pre" {
                            let el = scraper::ElementRef::wrap(node);
                            if let Some(el) = el {
                                let lang = el.descendent_elements().find_map(|child| {
                                    child
                                        .value()
                                        .classes()
                                        .find_map(|x| x.strip_prefix("language-"))
                                });
                                b.code(&el.text().collect::<String>(), lang, highlight);
                            }
                            skip = Some(node.id());
                            continue;
                        }
                        let mut link = None;
                        let prior = b.emphasis;
                        match name {
                            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                                b.end();
                                b.special("# ");
                                b.emphasis = prior.add_modifier(Modifier::BOLD);
                            }
                            "b" | "strong" | "th" => {
                                b.emphasis = prior.add_modifier(Modifier::BOLD)
                            }
                            "i" | "em" => b.emphasis = prior.add_modifier(Modifier::ITALIC),
                            "code" => b.emphasis = prior.fg(Color::Green),
                            "a" => {
                                link = b.link(base.as_ref(), e.attr("href"), false);
                                if link.is_some() {
                                    b.emphasis = prior.add_modifier(Modifier::UNDERLINED);
                                }
                            }
                            "img" => {
                                let number = b.link(base.as_ref(), e.attr("src"), true);
                                let alt = clean(e.attr("alt").unwrap_or("image"));
                                b.special(&format!(" [Image: {alt}]"));
                                if let Some(n) = number {
                                    b.special(&format!(" [{n}]"));
                                }
                            }
                            "ul" | "ol" => {
                                b.end();
                                b.lists.push((name == "ol").then_some(0));
                            }
                            "li" => {
                                b.end();
                                let marker = match b.lists.last_mut() {
                                    Some(Some(n)) => {
                                        *n += 1;
                                        format!("{n}. ")
                                    }
                                    _ => "• ".into(),
                                };
                                b.special(&format!(
                                    "{}{marker}",
                                    "  ".repeat(b.lists.len().saturating_sub(1).min(15))
                                ));
                            }
                            "blockquote" => {
                                b.end();
                                b.special("│ ");
                                b.emphasis = prior.add_modifier(Modifier::ITALIC);
                            }
                            "br" | "p" | "div" | "tr" | "section" | "article" | "table" => b.end(),
                            "hr" => {
                                b.end();
                                b.special("────────");
                                b.end();
                            }
                            _ => {}
                        }
                        b.stack.push((prior, link));
                    }
                    _ => {}
                },
                Edge::Close(node) => {
                    if let Node::Element(e) = node.value() {
                        let Some((prior, link)) = b.stack.pop() else {
                            continue;
                        };
                        b.emphasis = prior;
                        if let Some(n) = link {
                            b.special(&format!(" [{n}]"));
                        }
                        match e.name() {
                            "td" | "th" => b.special(" │ "),
                            "ol" | "ul" => {
                                b.end();
                                b.lists.pop();
                            }
                            "li" | "p" | "tr" | "div" | "article" | "section" | "blockquote"
                            | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => b.end(),
                            _ => {}
                        }
                    }
                }
            }
        }
        b.end();
        b.doc
    }
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn html_structure_and_no_active_content() {
        let article=Article{html:true,url:"https://example.org/item".into(),body:"<h2>保持</h2><script>bad</script><ol><li><strong>First</strong></li><li>Second</li></ol><a href='/doc'>doc</a><img src='cover.jpg' alt='Cover'><a href='javascript:void(1)'>bad URL</a><pre><code class='language-rust'>  fn main() {}\n</code></pre><table><tr><td>A</td><td>B</td></tr></table><p>\x1b]8;;https://example.org/\x07</p>".into(),..Default::default()};
        let d = Document::parse(&article, true);
        let s = d.text();
        assert_eq!(d.links.len(), 2);
        assert_eq!(d.links[0].url, "https://example.org/doc");
        assert!(d.links[1].image);
        for part in [
            "# 保持",
            "1. First",
            "2. Second",
            "doc [1]",
            "Image: Cover",
            "  fn main()",
            "A │ B",
        ] {
            assert!(s.contains(part), "{s:?}");
        }
        assert!(!s.contains("<script>") && !s.contains('\x1b') && !s.contains('\x07'));
    }
    #[test]
    fn clusters_and_soft_wrap() {
        let s = "e\u{301}語👩‍💻";
        assert_eq!(clip(s, 0, 1), "e\u{301}");
        assert_eq!(clip(s, 1, 2), "語");
        assert_eq!(clip(s, 3, 2), "👩‍💻");
        let d = Document::parse(
            &Article {
                body: s.into(),
                ..Default::default()
            },
            false,
        );
        let mut l = Layout::default();
        l.ensure(&d, 2, 10);
        assert_eq!(l.len(), 3);
        assert_eq!(l.find(&d, "語👩‍💻", 0, false), Some(1));
    }
}
