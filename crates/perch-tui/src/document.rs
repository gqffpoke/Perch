//! Convert untrusted input once on a worker. No terminal escapes or live assets.
//! DOM traversal is iterative: nested web markup must not grow the Rust stack.
mod layout;
use crate::Article;
use ego_tree::iter::Edge;
pub(crate) use layout::{Layout, TextPoint, Viewport, wrap_end};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use scraper::{Html, Node};
use std::ops::Range;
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

#[derive(Debug, Default, Clone, PartialEq)]
enum Kind {
    #[default]
    Text,
    Gap,
    Heading(u8),
    Rule(bool),
    Item(usize),
    Start(String),
    End,
    Table(usize),
}

#[derive(Debug, Default)]
struct Block {
    text: String,
    spans: Vec<(usize, Style)>,
    code: bool,
    kind: Kind,
    quote: usize,
    links: Vec<(Range<usize>, usize)>,
    hidden: Vec<Range<usize>>,
    inline: Vec<Range<usize>>,
    marks: Vec<Range<usize>>,
    cells: Vec<Block>,
    header: bool,
    extent: usize,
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

#[derive(Default)]
struct Builder {
    doc: Document,
    current: Block,
    space: bool,
    emphasis: Style,
    stack: Vec<(Style, Option<usize>)>,
    lists: Vec<Option<i64>>,
    quote: usize,
    active: Option<usize>,
    inline: usize,
    marked: usize,
    gap: bool,
    row: Option<Block>,
    table_start: usize,
    occupied: Vec<usize>,
    // Bound synthetic empty cells even for hostile span attributes.
    expanded: usize,
    colspan: usize,
    in_cell: bool,
}
fn http(base: Option<&Url>, raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok().or_else(|| base?.join(raw).ok())?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}
impl Builder {
    fn emit(&mut self, mut block: Block) {
        if self.gap && !self.doc.blocks.is_empty() {
            self.doc.blocks.push(Block {
                kind: Kind::Gap,
                quote: self
                    .quote
                    .min(self.doc.blocks.last().map_or(0, |b| b.quote)),
                ..Default::default()
            });
        }
        self.gap = false;
        block.quote = self.quote;
        self.doc.blocks.push(block);
    }
    fn end(&mut self) {
        if self.in_cell {
            self.space = true;
            return;
        }
        if !self.current.text.is_empty() {
            let block = std::mem::take(&mut self.current);
            let rule = match block.kind {
                Kind::Heading(n @ 1..=2) => Some(n == 1),
                _ => None,
            };
            self.emit(block);
            if let Some(heavy) = rule {
                self.emit(Block {
                    kind: Kind::Rule(heavy),
                    ..Default::default()
                })
            }
        }
        self.space = false;
    }
    fn boundary(&mut self) {
        self.end();
        if !self.in_cell {
            self.gap = true
        }
    }
    fn number(&mut self, n: usize) {
        let start = self.current.text.len();
        self.special(&format!(" [{n}]"));
        let r = start..self.current.text.len();
        self.current.links.push((r.clone(), n));
        self.current.hidden.push(r);
    }
    fn cell(&mut self) {
        if !self.in_cell {
            return;
        }
        if let Some(row) = self.row.as_mut() {
            row.cells.push(std::mem::take(&mut self.current));
            for _ in 1..self.colspan {
                row.cells.push(Block::default())
            }
        }
        self.in_cell = false;
        self.space = false;
    }
    fn finish_row(&mut self) {
        self.cell();
        if let Some(mut row) = self.row.take() {
            let header = row.header;
            row.kind = Kind::Table(row.cells.len());
            self.emit(row);
            if header {
                self.emit(Block {
                    kind: Kind::Rule(false),
                    ..Default::default()
                })
            }
        }
    }
    fn words(&mut self, raw: &str) {
        if raw.starts_with(char::is_whitespace) {
            self.space = true;
        }
        for part in raw.split_whitespace() {
            if self.space
                && !self.current.text.is_empty()
                && !self.current.text.ends_with([' ', '\n'])
            {
                self.current.push(" ", self.emphasis);
            }
            let start = self.current.text.len();
            self.current.push(&clean(part), self.emphasis);
            if start == self.current.text.len() {
                continue;
            }
            let range = start..self.current.text.len();
            if let Some(n) = self.active {
                if let Some((prev, id)) = self.current.links.last_mut()
                    && *id == n
                    && self.current.text[prev.end..start].trim().is_empty()
                {
                    prev.end = range.end
                } else {
                    self.current.links.push((range.clone(), n))
                }
            }
            if self.inline > 0 {
                if let Some(prev) = self.current.inline.last_mut()
                    && self.current.text[prev.end..start].trim().is_empty()
                {
                    prev.end = range.end
                } else {
                    self.current.inline.push(range.clone())
                }
            }
            if self.marked > 0 {
                self.current.marks.push(range)
            }

            self.space = true;
        }
        if !raw.is_empty() {
            self.space = raw.ends_with(char::is_whitespace);
        }
    }
    fn special(&mut self, text: &str) {
        self.current
            .push(text, Style::new().add_modifier(Modifier::BOLD));
    }
    fn link(&mut self, base: Option<&Url>, url: Option<&str>, image: bool) -> Option<usize> {
        let url = http(base, url?)?;
        self.doc.links.push(Link { url, image });
        Some(self.doc.links.len())
    }
    fn code(&mut self, raw: &str, syntax: Option<&str>, highlight: bool) {
        if self.in_cell {
            self.words(raw);
            return;
        }
        self.boundary();
        self.emit(Block {
            kind: Kind::Start(clean(syntax.unwrap_or(""))),
            ..Default::default()
        });
        let first = self.doc.blocks.len();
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
            self.finish_code(first);
            return;
        }
        #[cfg(not(feature = "syntax-highlighting"))]
        let _ = (syntax, highlight);
        for line in text {
            let mut b = Block {
                code: true,
                ..Default::default()
            };
            b.push(&line, Style::new());
            self.doc.blocks.push(b);
        }
        self.finish_code(first);
    }
    fn finish_code(&mut self, first: usize) {
        let lines = &mut self.doc.blocks[first..];
        let extent = lines
            .iter()
            .map(|l| l.text.width())
            .max()
            .unwrap_or_default();
        for l in lines {
            l.extent = extent;
            l.quote = self.quote
        }
        self.emit(Block {
            kind: Kind::End,
            ..Default::default()
        });
        self.gap = true;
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
            b.push(
                part,
                Style::new().fg(ratatui::style::Color::Rgb(c.r, c.g, c.b)),
            );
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
                                b.boundary();
                                b.current.kind = Kind::Heading(name.as_bytes()[1] - b'0');
                                b.emphasis = prior.add_modifier(Modifier::BOLD);
                            }
                            "b" | "strong" => b.emphasis = prior.add_modifier(Modifier::BOLD),
                            "i" | "em" => b.emphasis = prior.add_modifier(Modifier::ITALIC),
                            "code" | "kbd" => b.inline += 1,
                            "mark" => b.marked += 1,
                            "u" | "ins" => b.emphasis = prior.add_modifier(Modifier::UNDERLINED),
                            "s" | "strike" | "del" => {
                                b.emphasis = prior.add_modifier(Modifier::CROSSED_OUT)
                            }
                            "a" => {
                                link = b.link(base.as_ref(), e.attr("href"), false);
                                b.active = link;
                                if link.is_some() {
                                    b.emphasis = prior.add_modifier(Modifier::UNDERLINED);
                                }
                            }
                            "img" => {
                                let number = b.link(base.as_ref(), e.attr("src"), true);
                                let alt = clean(e.attr("alt").unwrap_or("image"));
                                let start = b.current.text.len() + 1;
                                b.special(&format!(" [Image: {alt}]"));
                                if let Some(target) = b.active.or(number) {
                                    let end = b.current.text.len();
                                    b.current.links.push((start..end, target));
                                }
                                if let Some(n) = number {
                                    b.number(n);
                                    if let Some(target) = b.active
                                        && let Some(last) = b.current.links.last_mut()
                                    {
                                        last.1 = target;
                                    }
                                }
                            }
                            "ul" | "ol" => {
                                b.end();
                                if b.lists.is_empty() {
                                    b.gap = true
                                }
                                b.lists.push((name == "ol").then(|| {
                                    e.attr("start").and_then(|v| v.parse().ok()).unwrap_or(1)
                                }));
                            }
                            "li" => {
                                b.end();
                                let depth = b.lists.len().saturating_sub(1);
                                let marker = match b.lists.last_mut() {
                                    Some(Some(n)) => {
                                        if let Some(v) =
                                            e.attr("value").and_then(|v| v.parse().ok())
                                        {
                                            *n = v
                                        }
                                        let m = format!("{n}. ");
                                        *n = n.saturating_add(1);
                                        m
                                    }
                                    _ => ["• ", "◦ ", "▪ "][depth % 3].to_string(),
                                };
                                b.special(&format!("{}{marker}", "  ".repeat(depth.min(15))));
                                b.current.kind = Kind::Item(b.current.text.width());
                            }
                            "blockquote" => {
                                b.boundary();
                                b.quote += 1
                            }
                            "br" if b.in_cell => b.special("\n"),
                            "br" => b.end(),
                            "p" if matches!(b.current.kind,Kind::Item(n) if b.current.text.width()==n) =>
                                {}
                            "p" | "div" | "section" | "article" => b.boundary(),
                            "table" => {
                                b.boundary();
                                b.table_start = b.doc.blocks.len();
                                b.occupied.clear();
                            }
                            "tr" => {
                                b.finish_row();
                                b.row = Some(Block::default());
                                for v in &mut b.occupied {
                                    *v = v.saturating_sub(1)
                                }
                            }
                            "th" | "td" => {
                                b.cell();
                                let span = |key| {
                                    e.attr(key)
                                        .and_then(|v| v.parse::<usize>().ok())
                                        .unwrap_or(1)
                                        .clamp(1, 256)
                                };
                                b.colspan = span("colspan");
                                if let Some(row) = &mut b.row {
                                    row.header |= name == "th";
                                    while b.expanded < 4096
                                        && b.occupied.get(row.cells.len()).is_some_and(|v| *v > 0)
                                    {
                                        b.expanded += 1;
                                        row.cells.push(Block::default())
                                    }
                                    b.colspan = b.colspan.min(4097 - b.expanded);
                                    b.expanded += b.colspan - 1;
                                    let i = row.cells.len();
                                    let end = i + b.colspan;
                                    b.occupied.resize(b.occupied.len().max(end), 0);
                                    b.occupied[i..end].fill(span("rowspan"));
                                    b.in_cell = true;
                                }
                            }
                            "hr" => {
                                b.boundary();
                                b.emit(Block {
                                    kind: Kind::Rule(false),
                                    ..Default::default()
                                });
                                b.gap = true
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
                            b.number(n);
                        }
                        match e.name() {
                            "a" => b.active = None,
                            "code" | "kbd" => b.inline -= 1,
                            "mark" => b.marked -= 1,
                            "td" | "th" => b.cell(),
                            "tr" => b.finish_row(),
                            "table" => {
                                b.finish_row();
                                let rows = &mut b.doc.blocks[b.table_start..];
                                let cols =
                                    rows.iter().map(|r| r.cells.len()).max().unwrap_or_default();
                                for r in rows {
                                    if matches!(r.kind, Kind::Table(_)) {
                                        r.kind = Kind::Table(cols)
                                    }
                                }
                                b.gap = true;
                            }
                            "ol" | "ul" => {
                                b.end();
                                b.lists.pop();
                                if b.lists.is_empty() {
                                    b.gap = true
                                }
                            }
                            "li" => b.end(),
                            "blockquote" => {
                                b.boundary();
                                b.quote -= 1
                            }
                            "p" | "div" | "article" | "section" | "h1" | "h2" | "h3" | "h4"
                            | "h5" | "h6" => b.boundary(),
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
        let mut lines = Vec::new();
        let mut table = false;
        let mut fence = String::new();
        for (i, b) in self.blocks.iter().enumerate() {
            let prefix = "> ".repeat(b.quote.min(64));
            let mut text = b.markdown(self);
            match &b.kind {
                Kind::Heading(n) => text = format!("{} {text}", "#".repeat(*n as usize)),
                Kind::Rule(_)
                    if i > 0
                        && matches!(self.blocks[i - 1].kind, Kind::Table(_) | Kind::Heading(_)) =>
                {
                    continue;
                }
                Kind::Rule(_) => text = "---".into(),
                Kind::Start(lang) => {
                    let delim = if lang.contains('`') { '~' } else { '`' };
                    let size = self.blocks[i + 1..]
                        .iter()
                        .take_while(|l| l.code)
                        .map(|l| run_delim(&l.text, delim))
                        .max()
                        .unwrap_or_default()
                        .max(run_delim(lang, delim));
                    fence = std::iter::repeat_n(delim, size.max(3)).collect();
                    text = format!("{fence}{lang}");
                }
                Kind::End => text = fence.clone(),
                Kind::Table(n) => {
                    let cells = b
                        .cells
                        .iter()
                        .map(|c| c.markdown(self).replace('|', "\\|").replace('\n', "<br>"));
                    let row = format!(
                        "| {} |",
                        cells
                            .chain(std::iter::repeat(String::new()))
                            .take(*n)
                            .collect::<Vec<_>>()
                            .join(" | ")
                    );
                    if !table {
                        lines.push(format!(
                            "{prefix}{}",
                            if b.header {
                                row.clone()
                            } else {
                                format!("|{}", "  |".repeat(*n))
                            }
                        ));
                        lines.push(format!("{prefix}|{}", " --- |".repeat(*n)));
                    }
                    if table || !b.header {
                        lines.push(format!("{prefix}{row}"))
                    }
                    table = true;
                    continue;
                }
                _ => {}
            }
            table = false;
            lines.push(format!("{prefix}{text}"));
        }
        lines.join("\n")
    }
}

fn run_delim(text: &str, delim: char) -> usize {
    text.split(|c| c != delim)
        .map(str::len)
        .max()
        .unwrap_or_default()
        + 1
}
fn ticks(text: &str) -> usize {
    run_delim(text, '`')
}
impl Block {
    fn markdown(&self, doc: &Document) -> String {
        let mut out = String::new();
        let mut last = 0;
        let mut ranges = self
            .links
            .iter()
            .map(|(r, n)| (r, Some(*n)))
            .chain(self.inline.iter().map(|r| (r, None)))
            .collect::<Vec<_>>();
        ranges.sort_by_key(|(r, _)| r.start);
        for (r, n) in ranges {
            if r.start < last {
                continue;
            }
            out.push_str(&self.text[last..r.start]);
            let t = &self.text[r.clone()];
            if self
                .hidden
                .binary_search_by_key(&r.start, |h| h.start)
                .is_ok()
            {
                last = r.end;
                continue;
            }
            if let Some(n) = n {
                let url = &doc.links[n - 1].url;
                if t.trim() == url {
                    out.push_str(url);
                } else {
                    out.push_str(&format!("[{t}]({url})"));
                }
            } else {
                let f = "`".repeat(ticks(t));
                out.push_str(&format!("{f}{t}{f}"))
            }
            last = r.end;
        }
        out.push_str(&self.text[last..]);
        out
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
            "## 保持",
            "1. First",
            "2. Second",
            "[doc](https://example.org/doc)",
            "Image: Cover",
            "  fn main()",
            "| A | B |",
        ] {
            assert!(s.contains(part), "{s:?}");
        }
        assert!(!s.contains("<script>") && !s.contains('\x1b') && !s.contains('\x07'));
    }
    #[test]
    fn copy_uses_source_structure() {
        let d = Document::parse(
            &Article {
                html: true,
                body: "<h2>Title</h2><p>hello world <a href='https://example.org/'>link</a></p>"
                    .into(),
                ..Default::default()
            },
            false,
        );
        let mut l = Layout::default();
        l.ensure(&d, 6, 100);
        let text = l.copy_range(&d, (0, 0), (l.len(), 99), 0);
        assert_eq!(text, "Title\nhello world link");
        assert!(d.text().contains("## Title"));
        assert!(d.text().contains("[link](https://example.org/)"));
    }

    #[test]
    fn table_layout_is_incremental_and_preserves_logical_cells() {
        let d = Document::parse(
            &Article {
                html: true,
                body: format!(
                    "<table><tr><td>key</td><td>{}</td></tr></table>",
                    "語".repeat(200)
                ),
                ..Default::default()
            },
            false,
        );
        let mut l = Layout::default();
        l.ensure(&d, 14, 4);
        assert_eq!(l.len(), 4);
        let top = l.reflow(&d, 20, 3, 5);
        assert!(top > 0);
        l.ensure(&d, 20, usize::MAX);
        assert_eq!(
            l.copy_range(&d, (0, 0), (l.len(), 19), 0),
            format!("key\t{}", "語".repeat(200))
        );
    }
    #[test]
    fn markdown_handles_combined_cells_and_code_delimiters() {
        let d=Document::parse(&Article{html:true,body:"<table><tr><th colspan='2'>A|B</th></tr><tr><td rowspan='2'>語</td><td>1</td></tr><tr><td>2</td></tr></table><pre>~~~</pre>".into(),..Default::default()},false);
        let text = d.text();
        for part in ["| A\\|B |  |", "| 語 | 1 |", "|  | 2 |"] {
            assert!(text.contains(part), "{text}")
        }
        let d2 = Document::parse(
            &Article {
                html: true,
                body: "<p><a href='https://example.org/'>https://example.org/</a></p><pre><code class='language-foo`bar'>~~~code</code></pre>"
                    .into(),
                ..Default::default()
            },
            false,
        );
        let text2 = d2.text();
        assert!(text2.contains("https://example.org/"), "{text2}");
        assert!(
            !text2.contains("[https://example.org/](https://example.org/)"),
            "{text2}"
        );
        assert!(text2.contains("~~~~foo`bar\n~~~code\n~~~~"), "{text2}");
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
