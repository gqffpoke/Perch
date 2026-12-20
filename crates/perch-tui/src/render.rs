//! The same renderer backs the real terminal and snapshot tests.
use crate::{
    document::{clean, clip},
    state::*,
    *,
};
use chrono::{DateTime, Local, Utc};
use chrono_tz::Tz;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Default)]
pub(super) struct Geometry {
    pub content: Rect,
    pub feeds: Rect,
    pub articles: Rect,
    pub preview: Rect,
    pub body: Rect,
    pub url: Rect,
    pub thumb: Rect,
}
impl Geometry {
    pub fn divider(self, x: u16, y: u16) -> &'static str {
        if !self.content.contains((x, y).into()) {
            return "";
        }
        if !self.feeds.is_empty() && x == self.feeds.right() {
            "side"
        } else if !self.preview.is_empty()
            && !self.articles.is_empty()
            && self.preview.x > self.articles.x
            && x == self.articles.right()
        {
            "right"
        } else if !self.articles.is_empty()
            && self.preview.y > self.articles.y
            && y == self.articles.bottom()
            && x >= self.articles.x
        {
            "bottom"
        } else {
            ""
        }
    }
    pub fn compute(rect: Rect, view: &View, reader: bool) -> Self {
        let mut result = Self {
            content: rect,
            ..Default::default()
        };
        let w = rect.width;
        let single = reader || view.maximized || view.mode == Mode::Single || w < 59;
        let left = view.sidebar && !single;
        let side = if left {
            view.fixed_side
                .unwrap_or((u32::from(w) * u32::from(view.side) / 100) as u16)
                .clamp(22, w.saturating_sub(37).max(22))
        } else {
            0
        };
        let x = if left { rect.x + side + 1 } else { rect.x };
        if left {
            result.feeds = Rect::new(rect.x, rect.y, side, rect.height);
        }
        let right = rect.right().saturating_sub(x);
        let remaining = Rect::new(x, rect.y, right, rect.height);
        let stacked = view.mode == Mode::Stacked && rect.height >= 11 && right >= 40;
        let wide = view.mode == Mode::Horizontal && right >= 77;
        if single || view.focus == Focus::Preview && (!view.preview || !stacked && !wide) {
            match if reader { Focus::Preview } else { view.focus } {
                Focus::Feeds => result.feeds = rect,
                Focus::Articles => result.articles = rect,
                Focus::Preview => {
                    result.preview = rect;
                    result.feeds = Rect::default();
                }
            }
        } else if view.preview && stacked {
            let b = ((u32::from(rect.height) * u32::from(view.bottom) / 100) as u16)
                .clamp(5, rect.height - 5);
            result.articles = Rect::new(x, rect.y, right, rect.height - b - 1);
            result.preview = Rect::new(x, rect.bottom() - b, right, b);
        } else if view.preview && wide {
            let pw = view
                .fixed_right
                .unwrap_or((u32::from(w) * u32::from(view.right) / 100) as u16)
                .clamp(40, right - 37);
            result.articles = Rect::new(x, rect.y, right - pw - 1, rect.height);
            result.preview = Rect::new(rect.right() - pw, rect.y, pw, rect.height);
        } else {
            result.articles = remaining;
        }
        result
    }
}

#[derive(Default)]
pub(super) struct Look {
    pub base: Style,
    pub accent: Style,
    pub focus: Style,
    pub subdued: Style,
    pub border: Style,
    pub metadata: Style,
    pub continuation: Style,
    pub code_fence: Style,
    pub table_header: Style,
    pub selected: Style,
    pub warning: Style,
    pub search: Style,
    pub score: Style,
    pub unread: Style,
    pub read: Style,
    pub updated: Style,
    pub hidden: Style,
    name: String,
    icons: String,
    zone: Option<Tz>,
    short: String,
    long: String,
}
impl Look {
    pub fn new(o: &Options) -> Self {
        let val = |p: &str, fallback: &str| {
            o.config
                .pointer(p)
                .and_then(|v| v.as_str())
                .unwrap_or(fallback)
                .to_owned()
        };
        let name = val("/ui/theme", "terminal");
        let base = o
            .theme
            .get("inherits")
            .and_then(|v| v.as_str())
            .unwrap_or(&name);
        let mut out = Self {
            zone: val("/ui/datetime/timezone", "local").parse().ok(),
            short: val("/ui/datetime/article_list", "%Y-%m-%d %H:%M"),
            long: val("/ui/datetime/article_detail", "%Y-%m-%d %H:%M:%S"),
            icons: val("/ui/icons", "unicode"),
            ..Default::default()
        };
        out.use_theme(base);
        if let Some(styles) = o.theme.get("styles").and_then(|v| v.as_object()) {
            for (key, v) in styles {
                let target = match key.as_str() {
                    "base" | "text" => &mut out.base,
                    "accent" | "header" => &mut out.accent,
                    "focus" => &mut out.focus,
                    "selected" | "selection" => &mut out.selected,
                    "muted" | "subdued" => &mut out.subdued,
                    "border" => &mut out.border,
                    "preview_metadata" => &mut out.metadata,
                    "preview_continuation" => &mut out.continuation,
                    "code_fence" => &mut out.code_fence,
                    "table_header" => &mut out.table_header,
                    "warning" | "error" => &mut out.warning,
                    "search" | "match" | "matches" => &mut out.search,
                    "score" => &mut out.score,
                    "unread" => &mut out.unread,
                    "read" => &mut out.read,
                    "updated" | "unconfirmed" => &mut out.updated,
                    "hidden" | "archived" => &mut out.hidden,
                    _ => continue,
                };
                let color = |k: &str| {
                    let name = v.get(k)?.as_str()?;
                    let text = o
                        .theme
                        .get("palette")
                        .and_then(|p| p.get(name))
                        .and_then(|c| c.as_str())
                        .unwrap_or(name);
                    text.parse::<Color>()
                        .ok()
                        .or_else(|| text.parse().ok().map(Color::Indexed))
                };
                if let Some(c) = color("fg") {
                    *target = target.fg(c);
                }
                if let Some(c) = color("bg") {
                    *target = target.bg(c);
                }
                for (k, m) in [
                    ("bold", Modifier::BOLD),
                    ("italic", Modifier::ITALIC),
                    ("underline", Modifier::UNDERLINED),
                ] {
                    if v.get(k).and_then(|b| b.as_bool()) == Some(true) {
                        *target = target.add_modifier(m);
                    }
                }
            }
            if (styles.contains_key("subdued") || styles.contains_key("muted"))
                && !styles.contains_key("preview_metadata")
            {
                out.metadata = out.subdued;
            }
            if styles.contains_key("border") {
                if !styles.contains_key("preview_continuation") {
                    out.continuation = out.border;
                }
                if !styles.contains_key("code_fence") {
                    out.code_fence = out.border;
                }
            }
            if (styles.contains_key("accent") || styles.contains_key("header"))
                && !styles.contains_key("table_header")
            {
                out.table_header = out.accent;
            }
        }
        out
    }
    fn use_theme(&mut self, name: &str) {
        self.name = name.to_owned();
        let (base, accent, muted) = match name {
            "dark" => (
                Style::new()
                    .bg(Color::Rgb(17, 24, 34))
                    .fg(Color::Rgb(225, 236, 239)),
                Color::Rgb(94, 212, 191),
                Color::Rgb(145, 166, 185),
            ),
            "light" => (
                Style::new()
                    .bg(Color::Rgb(248, 247, 242))
                    .fg(Color::Rgb(24, 41, 55)),
                Color::Rgb(0, 105, 101),
                Color::Rgb(92, 99, 104),
            ),
            "high-contrast" => (
                Style::new().bg(Color::Black).fg(Color::White),
                Color::Yellow,
                Color::White,
            ),
            "monochrome" => (Style::default(), Color::Reset, Color::Reset),
            _ => (Style::default(), Color::Cyan, Color::DarkGray),
        };
        self.base = base;
        self.read = base;
        self.unread = Style::new().add_modifier(Modifier::BOLD);
        self.search = Style::new().add_modifier(Modifier::UNDERLINED);
        self.score = Style::new().fg(accent);
        self.updated = Style::new().add_modifier(Modifier::ITALIC);
        self.hidden = Style::new().fg(muted);
        self.accent = Style::new().fg(accent).add_modifier(Modifier::BOLD);
        self.focus = self.accent.add_modifier(Modifier::REVERSED);
        self.subdued = Style::new().fg(match name {
            "dark" => Color::Rgb(180, 198, 212),
            "light" => Color::Rgb(65, 73, 80),
            "default" | "terminal" => Color::Gray,
            _ => muted,
        });
        self.border = Style::new().fg(muted);
        self.metadata = if name == "monochrome" {
            self.border.add_modifier(Modifier::DIM)
        } else {
            self.border
        };
        self.continuation = self.border;
        self.code_fence = self.border;
        self.table_header = self.accent;
        self.selected = Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
        self.warning = Style::new()
            .fg(if name == "monochrome" {
                Color::Reset
            } else {
                Color::LightRed
            })
            .add_modifier(Modifier::BOLD);
    }
    pub fn cycle(&mut self) {
        self.use_theme(match self.name.as_str() {
            "terminal" => "dark",
            "dark" => "light",
            "light" => "monochrome",
            "monochrome" => "high-contrast",
            _ => "terminal",
        });
    }
    /// Tint only explicit RGB backgrounds. Preserve terminal transparency otherwise.
    pub fn code_style(&self) -> Style {
        match (self.base.bg, self.accent.fg) {
            (Some(Color::Rgb(r, g, b)), Some(Color::Rgb(x, y, z))) => {
                let mix = |a: u8, b: u8| ((u16::from(a) * 7 + u16::from(b)) / 8) as u8;
                Style::new().bg(Color::Rgb(mix(r, x), mix(g, y), mix(b, z)))
            }
            _ => Style::new(),
        }
    }
    fn date(&self, ms: i64, long: bool) -> String {
        self.formatted_date(ms, if long { &self.long } else { &self.short })
    }
    fn formatted_date(&self, ms: i64, fmt: &str) -> String {
        let Some(date) = DateTime::<Utc>::from_timestamp_millis(ms) else {
            return "—".into();
        };

        let format = if chrono::format::StrftimeItems::new(fmt)
            .any(|item| matches!(item, chrono::format::Item::Error))
        {
            "%Y-%m-%d %H:%M"
        } else {
            fmt
        };
        let value = if let Some(tz) = self.zone {
            date.with_timezone(&tz).format(format).to_string()
        } else {
            date.with_timezone(&Local).format(format).to_string()
        };
        clean(&value)
    }
    fn icon<'a>(&self, unicode: &'a str, ascii: &'a str, nerd: &'a str) -> &'a str {
        match self.icons.as_str() {
            "ascii" => ascii,
            "nerd" => nerd,
            _ => unicode,
        }
    }
}
fn put(f: &mut Frame<'_>, area: Rect, row: u16, txt: impl AsRef<str>, style: Style) {
    if row >= area.height || area.width == 0 {
        return;
    }
    f.render_widget(
        Paragraph::new(clean(txt.as_ref())).style(style),
        Rect::new(area.x, area.y + row, area.width, 1),
    );
}
fn title(f: &mut Frame<'_>, area: Rect, label: &str, right: &str, focus: bool, look: &Look) {
    let p = if focus {
        look.icon("▸", ">", "▶")
    } else {
        " "
    };
    put(
        f,
        area,
        0,
        {
            let width = area.width as usize;
            let label = clip(label, 0, width.saturating_sub(3 + right.width()));
            let x = (width.saturating_sub(label.width()) / 2)
                .min(width.saturating_sub(label.width() + right.width() + 1))
                .max(2);
            columns(
                &format!("{p}{}{label}", " ".repeat(x - 1)),
                right,
                area.width,
            )
        },
        if focus { look.focus } else { look.accent },
    );
}
fn fit(index: usize, top: &mut usize, height: usize) {
    *top = (*top)
        .min(index)
        .max((index + 1).saturating_sub(height.max(1)));
}
fn columns(left: &str, right: &str, width: u16) -> String {
    let width = usize::from(width);
    let count = width.saturating_sub(right.width() + 1);
    let left = clip(left, 0, count);
    format!(
        "{left}{}{right}",
        " ".repeat(width.saturating_sub(left.width() + right.width()))
    )
}

fn grouped(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
fn tree(ui: &mut Ui, f: &mut Frame<'_>) {
    let area = ui.view.geo.feeds;
    if area.is_empty() {
        return;
    }
    let look = &ui.view.look;
    title(f, area, "Feeds", "", ui.view.focus == Focus::Feeds, look);
    let height = area.height.saturating_sub(1) as usize;
    fit(ui.nav, &mut ui.view.nav_top, height);
    let u = grouped(ui.page.unread).len();
    let v = grouped(ui.page.visible.unwrap_or_default()).len();
    let width = area.width as usize;
    for (i, s) in ui
        .tree
        .iter()
        .enumerate()
        .skip(ui.view.nav_top)
        .take(height)
    {
        let indicator = if s.error.is_some() {
            "!"
        } else if s.paused {
            "Ⅱ"
        } else if s.pinned {
            look.icon("◆", "*", "󰐃")
        } else if s.query.starts_with("folder:") {
            let mut path = s.path.clone();
            path.push(s.title.clone());
            if ui.collapsed.contains(&path) {
                look.icon("▸", ">", "▸")
            } else {
                look.icon("▾", "v", "▾")
            }
        } else {
            " "
        };
        let text = format!(
            "{}{} {}",
            "  ".repeat(s.path.len().min(10)),
            indicator,
            clean(&s.title)
        );
        let full = i == 1 || s.feed.is_some() || s.query.starts_with("folder:");
        let count = if full && width >= u + v + 17 {
            let unread = grouped(s.unread);
            let total = s.visible.map(grouped).unwrap_or_else(|| "…".into());
            format!("{unread:>u$} / {total:>v$} ")
        } else if !full && s.unread > 0 {
            format!("{} ", s.unread)
        } else if s.unread > 0 && width >= u + 6 {
            format!("{} ", grouped(s.unread))
        } else {
            String::new()
        };
        put(
            f,
            area,
            (i - ui.view.nav_top + 1) as u16,
            columns(&text, &count, area.width),
            if i == ui.nav {
                if ui.view.focus == Focus::Feeds {
                    look.selected
                } else {
                    look.accent
                }
            } else if s.error.is_some() {
                look.warning
            } else if s.paused {
                look.subdued
            } else {
                look.base
            },
        );
        if full && s.unread == 0 && !count.is_empty() && i != ui.nav {
            f.buffer_mut().set_style(
                Rect::new(
                    area.right() - count.width() as u16,
                    area.y + 1 + (i - ui.view.nav_top) as u16,
                    count.width() as u16,
                    1,
                ),
                look.subdued,
            );
        }
    }
}
fn articles(ui: &mut Ui, f: &mut Frame<'_>) {
    let area = ui.view.geo.articles;
    if area.is_empty() {
        return;
    }
    let look = &ui.view.look;
    let head = if ui.list_invalidated
        && let Some(previous) = &ui.displayed_title
    {
        format!("Previous · {previous}")
    } else if ui.filter.is_empty() {
        ui.source.title.clone()
    } else {
        format!("{} · {}", ui.source.title, ui.filter)
    };
    let total = ui.page.total.map_or_else(|| "…".into(), |n| n.to_string());
    let pos = if ui.page.rows.is_empty() {
        0
    } else {
        ui.offset + ui.index + 1
    };
    title(
        f,
        area,
        &head,
        &format!("{pos}/{total} "),
        ui.view.focus == Focus::Articles,
        look,
    );
    if ui.page.rows.is_empty() {
        let y = (area.height / 3).max(1);
        if ui.options.privacy_held {
            put(f, area, y, "  Reader paused · R Reload", look.warning);
        } else if ui.fetching_list || ui.browse_building() {
            put(f, area, y, "  Loading articles…", look.accent);
        } else if ui.order_unavailable() {
            put(f, area, y, "  Results incomplete · R Retry", look.warning);
        } else if let Some(id) = ui.source.feed
            && ui.filter.is_empty()
        {
            let failed = ui
                .page
                .sources
                .iter()
                .any(|s| s.feed == Some(id) && s.error.is_some());
            let (msg, style) = if failed {
                ("  Failed to fetch articles", look.warning)
            } else if ui.updating {
                ("  Fetching articles…", look.accent)
            } else {
                ("  No articles", look.accent)
            };
            put(f, area, y, msg, style);
        } else if ui.page.sources.is_empty() && ui.filter.is_empty() {
            put(f, area, y, "  No subscriptions yet", look.accent);
            put(
                f,
                area,
                y + 1,
                "  a Add  ·  i Import  ·  , Settings",
                look.base,
            );
        } else {
            put(
                f,
                area,
                y,
                if ui.query() == "is:unread" {
                    "  No unread articles"
                } else {
                    "  No matching articles"
                },
                look.accent,
            );
            if let Some(t) = ui.page.last_refresh {
                put(
                    f,
                    area,
                    y + 1,
                    format!("  Last refresh  {}", look.date(t, true)),
                    look.subdued,
                );
            }
            if let Some(t) = ui.page.next_refresh {
                put(
                    f,
                    area,
                    y + 2,
                    format!("  Next refresh  {}", look.date(t, true)),
                    look.subdued,
                );
            }
        }
        return;
    }
    let height = ui.view.step();
    fit(ui.index, &mut ui.view.top, height);
    let cap = ui
        .options
        .config
        .pointer("/ui/articles/feed_max_width")
        .and_then(|v| v.as_u64())
        .unwrap_or(16) as usize;
    let max_feed = if ui.source.feed.is_some() {
        0
    } else {
        ui.feed_width.min(cap)
    };
    let available = usize::from(area.width);
    let raw_date_width = ui
        .page
        .rows
        .iter()
        .skip(ui.view.top)
        .take(height)
        .map(|r| look.date(oldest(r, &ui.sort), false).width())
        .max()
        .unwrap_or(0);
    let min_title = 22usize;
    let date_width = if raw_date_width > 0 && available >= min_title + raw_date_width + 2 {
        raw_date_width
    } else {
        0
    };
    let feed_width = if raw_date_width > 0 && date_width == 0 {
        0
    } else {
        let used = min_title + if date_width > 0 { date_width + 2 } else { 0 };
        let room = available.saturating_sub(used);
        if room >= 3 { max_feed.min(room - 2) } else { 0 }
    };
    for (i, r) in ui
        .page
        .rows
        .iter()
        .enumerate()
        .skip(ui.view.top)
        .take(height)
    {
        let selected = ui.is_selected(i);
        let state = if selected {
            look.icon("✓", "+", "󰄬")
        } else if !r.read {
            look.icon("●", "o", "●")
        } else {
            " "
        };
        let flag = if r.hidden {
            "×"
        } else if r.unconfirmed {
            "↻"
        } else if r.starred {
            look.icon("★", "*", "")
        } else if r.read_later {
            "B"
        } else {
            " "
        };
        let selected_style = if i == ui.index && ui.view.focus == Focus::Articles {
            look.selected
        } else if i == ui.index || selected {
            look.accent
        } else if r.score > 0 {
            look.score
        } else if r.removed || r.hidden {
            look.hidden
        } else if r.unconfirmed {
            look.updated
        } else if !r.read {
            look.unread
        } else {
            look.read
        };
        let mut text = format!(
            "{}{}{} ",
            if i == ui.index { ">" } else { " " },
            state,
            flag
        );
        if date_width > 0 {
            let date = look.date(oldest(r, &ui.sort), false);
            text += &date;
            text += " ".repeat(date_width - date.width() + 2).as_str();
        }
        if feed_width > 0 {
            text += &feed_column(&clean(&r.feed), feed_width, look.icons == "ascii");
            text += "  ";
        }
        let display = clean(&r.title);
        let headline = if display.trim().is_empty() {
            "(Untitled)"
        } else {
            display.as_str()
        };
        let y = ((i - ui.view.top) * ui.view.density + 1) as u16;
        let mut line = Line::from(Span::raw(text));
        if r.matched.split(',').any(|f| f.trim() == "title") {
            let mut cursor = 0;
            for (a, b) in
                crate::highlights::spans(headline, &ui.highlights, perch_core::DisplayField::Title)
            {
                line.push_span(&headline[cursor..a]);
                line.push_span(Span::styled(&headline[a..b], look.search));
                cursor = b;
            }
            line.push_span(&headline[cursor..]);
        } else {
            line.push_span(headline);
        }
        f.render_widget(
            Paragraph::new(line).style(selected_style),
            Rect::new(area.x, area.y + y, area.width, 1).intersection(area),
        );
        if ui.view.density >= 2 {
            put(
                f,
                area,
                y + 1,
                format!("    score {}   {}", r.score, r.tags.join("  ")),
                look.subdued,
            );
        }
        if ui.view.density >= 3 {
            put(f, area, y + 2, format!("    {}", r.matched), look.subdued);
        }
    }
}
fn detail(ui: &mut Ui, f: &mut Frame<'_>) {
    let area = ui.view.geo.preview;
    if area.is_empty() {
        return;
    }
    let look = &ui.view.look;
    let d = &mut ui.detail;
    let Some(a) = d.value.as_ref() else {
        if ui.page.rows.get(ui.index).is_some_and(|r| r.removed) && d.spotlight.is_none() {
            put(f, area, 2, "  Article no longer available", look.warning);
        } else if !ui.page.rows.is_empty() || d.spotlight.is_some() {
            put(f, area, 2, "  Loading…", look.subdued);
        }
        return;
    };
    use ratatui::widgets::{Scrollbar, ScrollbarState};
    if area.width < 3 || area.height < 3 {
        return;
    }
    let width = area.width - 2;
    let mut title = clean(&a.row.title);
    let mut titles = Vec::new();
    let url = clean(&a.url);
    let has_url = !url.is_empty() && width >= 8 && area.height >= 6;
    let limit = area
        .height
        .saturating_sub(6 + u16::from(has_url))
        .clamp(1, 3);
    for i in 0..limit {
        let more = title.width() > width as usize;
        let last = more && i + 1 == limit;
        let piece = if last {
            clip(&title, 0, usize::from(width - 1))
        } else {
            &title[..crate::document::wrap_end(&title, 0, width as usize)]
        };
        titles.push(format!("{}{}", piece, if last { "…" } else { "" }));
        if !more {
            break;
        }
        title = title[piece.len()..].trim_start().to_owned();
    }

    let title_height = titles.len() as u16;
    let mut start = title_height;
    f.render_widget(
        Paragraph::new(titles.into_iter().map(Line::from).collect::<Vec<_>>()).style(
            if d.reader || ui.view.focus == Focus::Preview {
                look.accent
            } else {
                look.base
            }
            .add_modifier(Modifier::BOLD),
        ),
        Rect::new(area.x + 1, area.y, width, title_height),
    );
    if area.height >= start + 6 + u16::from(has_url) {
        put(
            f,
            area,
            start,
            if a.author.is_empty() {
                format!(" {}", a.row.feed)
            } else {
                format!(" {} · {}", a.row.feed, a.author)
            },
            look.subdued,
        );
        start += 1;
    }
    if area.height >= start + 5 + u16::from(has_url) {
        let fetched = look.date(a.row.fetched, true);
        let date = if let Some(t) = a.row.published {
            let published = look.date(t, true);
            let p_short = look.formatted_date(t, "%m/%d %H:%M");
            let f_short = look.formatted_date(a.row.fetched, "%m/%d %H:%M");
            let p_day = look.formatted_date(t, "%m/%d");
            let f_day = look.formatted_date(a.row.fetched, "%m/%d");
            [
                format!("Published {published} · Fetched {fetched}"),
                format!("Pub {published} · Fetch {fetched}"),
                format!("{published} · {fetched}"),
                format!("{p_short} · {f_short}"),
                format!("{p_day} · {f_day}"),
                published,
                p_short,
                p_day,
            ]
            .into_iter()
            .find(|v| v.width() <= width as usize)
            .unwrap_or_default()
        } else {
            let f_short = look.formatted_date(a.row.fetched, "%m/%d %H:%M");
            let f_day = look.formatted_date(a.row.fetched, "%m/%d");
            [
                format!("Fetched {fetched}"),
                format!("Fetch {fetched}"),
                format!("Fetch {f_short}"),
                format!("Fetch {f_day}"),
                f_short,
                f_day,
            ]
            .into_iter()
            .find(|v| v.width() <= width as usize)
            .unwrap_or_default()
        };
        if !date.is_empty() {
            put(f, area, start, format!(" {date}"), look.metadata);
            start += 1;
        }
    }
    if has_url {
        let shown = if url.width() > width as usize {
            format!("{}…", clip(&url, 0, width as usize - 1))
        } else {
            url
        };
        ui.view.geo.url = Rect::new(area.x + 1, area.y + start, shown.width() as u16, 1);
        f.render_widget(
            Span::styled(shown, look.accent.add_modifier(Modifier::UNDERLINED)),
            ui.view.geo.url,
        );
        start += 1;
    }
    if area.height >= start + 4 {
        f.render_widget(
            Block::new()
                .borders(Borders::BOTTOM)
                .border_style(look.border),
            Rect::new(area.x + 1, area.y + start, width, 1),
        );
        start += 1;
    }
    let body = Rect::new(
        area.x + 1,
        area.y + start,
        width,
        area.height.saturating_sub(start),
    );
    ui.view.geo.body = body;
    let h = body.height as usize;
    d.top = d.layout.reflow(&d.doc, width.into(), d.top, h);
    d.layout
        .ensure(&d.doc, width.into(), d.top.saturating_add(h + 30));
    d.top = d.top.min(d.layout.len().saturating_sub(h));
    if d.layout.len() > h {
        let total = d.layout.estimate(&d.doc);
        let mut state = ScrollbarState::new(total - h + 1)
            .position(d.top)
            .viewport_content_length(h);
        f.render_stateful_widget(
            Scrollbar::default()
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .thumb_symbol("█")
                .track_style(look.continuation)
                .thumb_style(look.accent),
            Rect::new(body.right(), body.y, 1, body.height),
            &mut state,
        );
        // Read the rendered thumb to keep hit testing aligned with Ratatui rounding.
        for y in body.y..body.bottom() {
            if f.buffer_mut()[(body.right(), y)].symbol() == "█" {
                let thumb = &mut ui.view.geo.thumb;
                if thumb.is_empty() {
                    *thumb = Rect::new(body.right(), y, 1, 1);
                } else {
                    thumb.height += 1;
                }
            }
        }
    }
    if d.layout.len() == 0 {
        put(
            f,
            body,
            0,
            "No body saved · o Open in browser",
            look.subdued,
        );
        return;
    }
    d.layout.draw(
        &d.doc,
        f,
        body,
        crate::document::Viewport {
            top: d.top,
            x: d.x,
            find: &d.find,
            look,
            selected: d.selection.map(|(a, b)| (a.min(b), a.max(b))),
        },
    );
}
fn status(ui: &Ui, f: &mut Frame<'_>, bar: Rect) {
    let look = &ui.view.look;
    let mode = if ui.options.recovery.is_some() || ui.options.privacy_held {
        "RECOVERY"
    } else if ui.options.read_only {
        "READ ONLY"
    } else if ui.detail.reader {
        "READER"
    } else if ui.anchor.is_some() {
        "VISUAL"
    } else {
        "NORMAL"
    };
    let (label, style) = if let Some((s, _, warn)) = &ui.note {
        (s.clone(), if *warn { look.warning } else { look.accent })
    } else if let Some(start) = ui.busy
        && (ui.bulk_cancel.is_some() || start.elapsed() >= std::time::Duration::from_millis(100))
    {
        let stage = crate::progress_stage(start.elapsed());
        let cancellable = ui.bulk_cancel.is_some() || ui.fetching_list;
        let suffix = if cancellable { " · Ctrl+C Cancel" } else { "" };
        let label = match stage {
            0 | 1 if ui.bulk_cancel.is_some() => "Preparing bulk operation…",
            0 | 1 => "Working…",
            2 => "Still working…",
            _ if ui.bulk_cancel.is_some() => "Bulk operation still in progress",
            _ if ui.fetching_list => "Article list still in progress",
            _ => "Backend request still in progress",
        };
        (format!("{label}{suffix}"), look.accent)
    } else if ui.browse_building() {
        (
            "Counting articles… · Esc / Ctrl+C Cancel".into(),
            look.accent,
        )
    } else if ui.replacing_list {
        ("Loading article list… · Ctrl+C Cancel".into(), look.accent)
    } else if ui.order_unavailable() {
        ("Results incomplete · R Retry".into(), look.warning)
    } else if ui.updating {
        ("Updating feeds… · rc Cancel".into(), look.accent)
    } else {
        let stamp = ui
            .page
            .last_refresh
            .map(|ms| format!("  │  Last refresh {}", look.date(ms, true)))
            .unwrap_or_default();
        let selection = if ui.selected_count() == 0 {
            String::new()
        } else {
            format!("  │  {} selected", ui.selected_count())
        };
        let update = if ui.changed {
            "  │  New data · R Reload"
        } else {
            ""
        };
        (
            format!(" {} unread{selection}{update}{stamp}", ui.page.unread),
            look.accent,
        )
    };
    let mut y = 0;
    if ui.view.status
        || ui.order_unavailable()
        || ui.note.is_some()
        || ui.confirm.is_some()
        || ui.bulk_cancel.is_some()
        || ui.bulk_confirm.is_some()
    {
        put(
            f,
            bar,
            y,
            columns(&label, &format!(" {mode} "), bar.width),
            style,
        );
        y += 1;
    }
    let help = if let Some((label, _)) = &ui.bulk_confirm {
        label.clone()
    } else if let Some((label, _)) = &ui.confirm {
        label.clone()
    } else if ui.show_prefix {
        format!(" {}   ? Help   Esc Cancel", ui.prefix)
    } else if !ui.prefix.is_empty() {
        ui.prefix.clone()
    } else {
        let commands: &[&str] = if ui.detail.reader {
            &[
                "back",
                "page_down",
                "open_next_reader",
                "open_previous_reader",
                "help",
                "palette",
                "find",
                "links",
                "images",
                "copy_selection_text",
            ]
        } else if ui.view.focus == Focus::Feeds {
            &[
                "reader",
                "feed_add",
                "feed_settings",
                "help",
                "palette",
                "feed_search",
                "update_current",
                "quit",
            ]
        } else {
            &[
                "reader",
                "open",
                "toggle_read",
                "help",
                "palette",
                "filter",
                "reload_list",
                "quit",
            ]
        };
        let mut line = String::new();
        for &cmd in commands {
            if ui.blocked(cmd).is_some() {
                continue;
            }
            if let Some(key) = ui.representative(cmd) {
                let label = match cmd {
                    "page_down" => "Page".into(),
                    "open_next_reader" => "Next".into(),
                    "open_previous_reader" => "Prev".into(),
                    "palette" => "Commands".into(),
                    "reader" if ui.view.focus != Focus::Feeds => "Reader".into(),
                    "open" => "Browser".into(),
                    _ => ui.label(cmd),
                };
                let item = format!(" {key} {label}  ");
                if line.width() + item.width() <= usize::from(bar.width) {
                    line += &item;
                }
            }
        }
        line
    };
    put(
        f,
        bar,
        y,
        help,
        if ui.confirm.is_some() || ui.bulk_confirm.is_some() {
            look.warning
        } else {
            look.base
        },
    );
}
// Retain original character boundaries even when lowercasing expands a scalar.
fn command_line(text: &str, query: &str, highlight: Style) -> Line<'static> {
    let searchable = text
        .rsplit_once("   · [")
        .filter(|(_, suffix)| suffix.ends_with(']'))
        .map_or(text, |(head, _)| head);
    let lower = searchable.to_lowercase();
    let fields: Vec<&str> = lower.split("   · ").collect();
    let mut matched = vec![false; lower.len()];
    for group in query.to_lowercase().split('|') {
        if group.trim().is_empty() || crate::actions::rank_fields(&fields, group).is_none() {
            continue;
        }
        for term in group.split_whitespace() {
            if let Some(start) = lower.find(term) {
                matched[start..start + term.len()].fill(true);
            } else {
                let mut chars = lower.char_indices();
                let positions: Option<Vec<_>> = term
                    .chars()
                    .map(|c| chars.find(|(_, x)| *x == c).map(|(i, _)| i))
                    .collect();
                if let Some(indices) = positions {
                    for i in indices {
                        matched[i] = true;
                    }
                }
            }
        }
    }
    let mut line = Line::default();
    let mut offset = 0;
    for c in searchable.chars() {
        let end = offset + c.to_lowercase().map(char::len_utf8).sum::<usize>();
        let style = if matched[offset..end].contains(&true) {
            highlight
        } else {
            Style::default()
        };
        line.push_span(Span::styled(c.to_string(), style));
        offset = end;
    }
    if searchable.len() < text.len() {
        line.push_span(Span::raw(text[searchable.len()..].to_owned()));
    }
    line
}

#[test]
fn command_matches_respect_groups_and_original_unicode() {
    let style = Style::new().add_modifier(Modifier::UNDERLINED);
    let line = command_line("İstanbul · Mark read", "İST mrk | read absent", style);
    let marked: String = line
        .spans
        .iter()
        .filter(|s| s.style == style)
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(marked, "İstMrk");
}

fn modal(ui: &Ui, f: &mut Frame<'_>) {
    let g = ui.view.geo.content;
    let l = &ui.view.look;
    let (title, lines, i, input) = if let Some(p) = &ui.prompt {
        (&p.label, &p.items, p.index, Some(&p.editor))
    } else if let Some(p) = &ui.panel {
        (&p.title, &p.lines, p.index, None)
    } else {
        return;
    };
    let w = g
        .width
        .saturating_sub(if g.width > 60 { 8 } else { 2 })
        .min(118);
    let extra = if input.is_some() { 4 } else { 2 };
    let max_rows = if input.is_some() { 9 } else { usize::MAX };
    let h = g
        .height
        .min((lines.len().min(max_rows).min(60000) as u16 + extra).max(4));
    let area = Rect::new(g.x + (g.width - w) / 2, g.y + (g.height - h) / 2, w, h);
    f.render_widget(Clear, area);
    let hint = if input.is_none() {
        ui.panel.as_ref().map_or("", |p| match p.kind.as_str() {
            "rules" => " · t Test   a Apply",
            "rule_test" | "import_preview" => " · Enter Confirm",
            "settings" => " · e Edit",
            "feed_settings" => " · e Edit · m Apply proposed move",
            "notifications" => " · Enter Read",
            "backups" => " · c Create   r Restore",
            "feed_search" | "feed_add" | "feed_discover" => " · Enter Choose",
            _ => "",
        })
    } else {
        ""
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {}{hint} ", clean(title)))
        .style(l.base)
        .border_style(l.accent);
    let inside = block.inner(area);
    f.render_widget(block, area);
    let mut start = 0;
    if let Some(e) = input {
        let avail = usize::from(inside.width.saturating_sub(4));
        let before = e.value[..e.pos].width();
        let origin = before.saturating_sub(avail);
        let visible = clip(&e.value, origin, avail + 1);
        put(f, inside, 0, format!("> {visible}"), l.base);
        if inside.width > 3 && inside.height > 0 {
            f.set_cursor_position((inside.x + 2 + (before - origin) as u16, inside.y));
        }
        start = 2;
    }
    let count = inside.height.saturating_sub(start) as usize;
    let top = i.saturating_add(1).saturating_sub(count);
    for (n, s) in lines.iter().enumerate().skip(top).take(count) {
        let style = if n == i
            && ui.prompt.as_ref().is_none_or(|p| {
                p.explicit
                    || !matches!(
                        p.command.as_str(),
                        "feed_move" | "feed_folder" | "feed_auth" | "command"
                    )
            }) {
            l.selected
        } else {
            l.base
        };
        let y = start + (n - top) as u16;
        let visible = clip(
            s,
            ui.panel.as_ref().map_or(0, |p| p.scroll),
            inside.width.into(),
        );
        if let Some(p) = ui.prompt.as_ref().filter(|p| {
            matches!(p.command.as_str(), "command" | "palette") && !p.editor.value.is_empty()
        }) {
            let query = if p.command == "command"
                && let Some((head, _)) = p.editor.value.trim().split_once(' ')
                && s.split_whitespace()
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case(head))
            {
                head
            } else {
                p.editor.value.as_str()
            };
            let line = command_line(&clean(visible), query, l.search);
            f.render_widget(
                Paragraph::new(line).style(style),
                Rect::new(inside.x, inside.y + y, inside.width, 1),
            );
        } else {
            put(f, inside, y, visible, style);
        }
    }
}
pub(super) fn render(ui: &mut Ui, f: &mut Frame<'_>) {
    let area = f.area();
    let l = &ui.view.look;
    let note = ui.note.is_some()
        || ui.order_unavailable()
        || ui.confirm.is_some()
        || ui.bulk_cancel.is_some()
        || ui.bulk_confirm.is_some();
    let bars = (u16::from(ui.view.status || note)
        + u16::from(
            ui.view.guide || ui.confirm.is_some() || ui.bulk_confirm.is_some() || ui.show_prefix,
        ))
    .min(area.height);
    let content = Rect::new(area.x, area.y, area.width, area.height - bars);
    let bar = Rect::new(area.x, content.bottom(), area.width, bars);
    ui.view.geo = Geometry::compute(content, &ui.view, ui.detail.reader);
    let g = ui.view.geo;
    f.render_widget(Block::new().style(l.base), area);
    let border = |name| {
        if ui.drag == name || (ui.drag.is_empty() && ui.hover == name) {
            l.accent
        } else {
            l.border
        }
    };
    for (x, name) in [(g.feeds.right(), "side"), (g.articles.right(), "right")] {
        if x > 0 && x < area.right() {
            let divider = Rect::new(x, content.y, 1, content.height);
            f.render_widget(
                Block::new()
                    .borders(Borders::LEFT)
                    .border_style(border(name)),
                divider,
            );
        }
    }
    if g.preview.y > g.articles.y && !g.articles.is_empty() {
        f.render_widget(
            Block::new()
                .borders(Borders::TOP)
                .border_style(border("bottom")),
            Rect::new(g.articles.x, g.articles.bottom(), g.articles.width, 1),
        );
    }
    tree(ui, f);
    articles(ui, f);
    detail(ui, f);
    status(ui, f, bar);
    if ui.show_prefix && ui.prompt.is_none() && ui.panel.is_none() && ui.confirm.is_none() {
        prefix_guide(ui, f, content);
    }
    modal(ui, f);
    #[cfg(feature = "inline-images")]
    if let Some(image) = &ui.image
        && ui.prompt.is_none()
    {
        f.render_widget(Clear, content);
        f.render_widget(ratatui_image::Image::new(image), content);
        if ui.note.is_none() {
            f.render_widget(Clear, bar);
            put(
                f,
                bar,
                0,
                " s Save as · y Copy URL · Esc Close image",
                ui.view.look.accent,
            );
        }
    }
}

fn feed_column(feed: &str, width: usize, ascii: bool) -> String {
    if width == 0 {
        return String::new();
    }
    let mut value = if feed.width() > width {
        format!(
            "{}{}",
            clip(feed, 0, width - 1),
            if ascii { "." } else { "…" }
        )
    } else {
        feed.to_owned()
    };
    value.push_str(&" ".repeat(width.saturating_sub(value.width())));
    value
}
#[test]
fn feed_column_pads_by_terminal_cells() {
    assert_eq!(feed_column("長い名前", 4, false), "長… ");
    assert_eq!(feed_column("RSS", 4, false), "RSS ");
    assert_eq!(feed_column("長い", 1, true), ".");
    assert_eq!(feed_column("RSS", 0, false), "");
}

fn prefix_guide(ui: &Ui, f: &mut Frame<'_>, content: Rect) {
    let width = usize::from(content.width);
    let height = usize::from(content.height / 2);
    if width == 0 || height == 0 {
        return;
    }
    let items: Vec<_> = ui
        .bindings()
        .iter()
        .filter(|(k, v)| {
            k.starts_with(&ui.prefix) && v.first().is_some_and(|c| ui.blocked(c).is_none())
        })
        .map(|(k, v)| {
            let label = v
                .iter()
                .map(|cmd| ui.label(cmd))
                .collect::<Vec<_>>()
                .join("; ");
            format!(" {k} {label}")
        })
        .collect();
    let cell = items
        .iter()
        .map(|s| s.width() + 2)
        .max()
        .unwrap_or(width)
        .min(width);
    let cols = width / cell;
    let rows = items.len().div_ceil(cols).min(height);
    let overflow = items.len() > rows * cols;
    let visible = rows * cols - usize::from(overflow);
    let area = Rect::new(
        content.x,
        content.bottom() - rows as u16,
        content.width,
        rows as u16,
    );
    f.render_widget(Clear, area);
    for (i, s) in items.iter().take(visible).enumerate() {
        put(
            f,
            Rect::new(
                area.x + ((i % cols) * cell) as u16,
                area.y,
                cell as u16,
                area.height,
            ),
            (i / cols) as u16,
            s.as_str(),
            ui.view.look.base,
        );
    }
    if overflow {
        put(
            f,
            Rect::new(
                area.x + ((cols - 1) * cell) as u16,
                area.y,
                cell as u16,
                area.height,
            ),
            area.height - 1,
            format!(" +{} · ? Help", items.len() - visible),
            ui.view.look.accent,
        );
    }
}
