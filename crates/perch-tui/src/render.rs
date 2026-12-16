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
}
impl Geometry {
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
            long: val("/ui/datetime/article_detail", "%Y-%m-%d %H:%M:%S %:z"),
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
        self.subdued = Style::new().fg(muted);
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
    fn date(&self, ms: i64, long: bool) -> String {
        let Some(date) = DateTime::<Utc>::from_timestamp_millis(ms) else {
            return "—".into();
        };
        let fmt = if long { &self.long } else { &self.short };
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
fn title(f: &mut Frame<'_>, area: Rect, label: &str, focus: bool, look: &Look) {
    let p = if focus {
        look.icon("▸", ">", "▶")
    } else {
        " "
    };
    put(
        f,
        area,
        0,
        format!("{p} {label}"),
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

fn tree(ui: &mut Ui, f: &mut Frame<'_>) {
    let area = ui.view.geo.feeds;
    if area.is_empty() {
        return;
    }
    let look = &ui.view.look;
    title(f, area, "Feeds", ui.view.focus == Focus::Feeds, look);
    let height = area.height.saturating_sub(1) as usize;
    fit(ui.nav, &mut ui.view.nav_top, height);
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
        let count = if s.unread > 0 {
            format!("{} ", s.unread)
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
        &columns(
            &head,
            &format!("{pos}/{total} "),
            area.width.saturating_sub(2),
        ),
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
        let date = look.date(oldest(r, &ui.sort), false);
        let feed = clean(&r.feed);
        if area.width as usize >= date.width() + 22 {
            text += &date;
            text.push_str("  ");
        }
        if area.width as usize > text.width() + 36 && !feed.is_empty() {
            text += clip(&feed, 0, 14);
            text.push_str("  ");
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
                format!("    {feed} · score {}   {}", r.score, r.tags.join("  ")),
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
    title(
        f,
        area,
        if d.reader { "Reader" } else { "Preview" },
        d.reader || ui.view.focus == Focus::Preview,
        look,
    );
    let Some(a) = d.value.as_ref() else {
        if ui.page.rows.get(ui.index).is_some_and(|r| r.removed) && d.spotlight.is_none() {
            put(f, area, 2, "  Article no longer available", look.warning);
        } else if !ui.page.rows.is_empty() || d.spotlight.is_some() {
            put(f, area, 2, "  Loading…", look.subdued);
        }
        return;
    };
    let short = area.height < 9;
    put(
        f,
        area,
        1,
        format!(" {}", a.row.title),
        look.base.add_modifier(Modifier::BOLD),
    );
    let mut start = 2;
    if !short {
        put(
            f,
            area,
            2,
            format!(" {}  {}", a.row.feed, a.author),
            look.accent,
        );
        if let Some(t) = a.row.published {
            put(
                f,
                area,
                3,
                format!(" Published  {}", look.date(t, true)),
                look.subdued,
            );
            start = 4;
        } else {
            start = 3;
        }
        put(
            f,
            area,
            start,
            format!(" Fetched    {}", look.date(a.row.fetched, true)),
            look.subdued,
        );
        start += 2;
    }
    let body = Rect::new(
        area.x + 1,
        area.y + start,
        area.width.saturating_sub(2),
        area.height.saturating_sub(start),
    );
    ui.view.geo.body = body;
    let h = usize::from(body.height);
    d.layout
        .ensure(&d.doc, body.width.into(), d.top.saturating_add(h + 30));
    d.top = d.top.min(d.layout.len().saturating_sub(h));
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
    let lines = d.layout.lines(
        &d.doc,
        d.top,
        h,
        d.x,
        (&d.find, look.search),
        d.selection.map(|(a, b)| (a.min(b), b.max(a))),
    );
    f.render_widget(Paragraph::new(lines), body);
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
        ui.bindings()
            .iter()
            .filter(|(k, _)| k.starts_with(&ui.prefix))
            .map(|(k, v)| format!("{k} {}", v.join("; ")))
            .collect::<Vec<_>>()
            .join("  ")
    } else if !ui.prefix.is_empty() {
        ui.prefix.clone()
    } else if ui.detail.reader {
        " Esc Back   Space Page   J/K Next/Prev   / Find   l Links   I Images   y Copy   ? Help"
            .into()
    } else {
        " ? Help   Enter Reader   o Browser   m Read   / Filter   Ctrl+P Commands   R Reload   q Quit".into()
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
            "feed_search" | "feed_add" => " · Enter Choose",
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
        put(
            f,
            inside,
            start + (n - top) as u16,
            clip(
                s,
                ui.panel.as_ref().map_or(0, |p| p.scroll),
                inside.width.into(),
            ),
            if n == i { l.selected } else { l.base },
        );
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
    for x in [g.feeds.right(), g.articles.right()] {
        if x > 0 && x < area.right() {
            let divider = Rect::new(x, content.y, 1, content.height);
            f.render_widget(
                Block::new().borders(Borders::LEFT).border_style(l.subdued),
                divider,
            );
        }
    }
    if g.preview.y > g.articles.y && !g.articles.is_empty() {
        f.render_widget(
            Block::new().borders(Borders::TOP).border_style(l.subdued),
            Rect::new(g.articles.x, g.articles.bottom(), g.articles.width, 1),
        );
    }
    tree(ui, f);
    articles(ui, f);
    detail(ui, f);
    status(ui, f, bar);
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
