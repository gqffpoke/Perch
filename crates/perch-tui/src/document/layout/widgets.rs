//! Render visible article fragments with the same coordinates used by hit testing.
use super::*;
use crate::render::Look;
use ratatui::{
    Frame,
    layout::{Constraint, Rect},
    widgets::{Block as Panel, BorderType, Borders, Cell, List, ListItem, Paragraph, Row, Table},
};
pub(crate) struct Viewport<'a> {
    pub top: usize,
    pub x: usize,
    pub find: &'a str,
    pub selected: Option<(TextPoint, TextPoint)>,
    pub look: &'a Look,
}
impl Layout {
    pub fn draw(&self, doc: &Document, f: &mut Frame<'_>, area: Rect, v: Viewport<'_>) {
        let look = v.look;
        let mut list_end = 0;
        for (y, n) in (v.top..self.len()).take(area.height as usize).enumerate() {
            let (id, s, _) = self.parts[n];
            let b = &doc.blocks[id];
            let row = Rect::new(area.x, area.y + y as u16, area.width, 1);
            let mut inner = row;
            for _ in 0..b.quote.min(self.width.saturating_sub(6) / 2) {
                f.render_widget(
                    Panel::new()
                        .borders(Borders::LEFT)
                        .border_style(look.border),
                    inner,
                );
                inner.x += 2;
                inner.width -= 2;
            }
            if n < list_end {
                continue;
            }
            if matches!(b.kind, Kind::Item(_)) {
                // Hand consecutive items to List together. Only clip items at viewport edges.
                let mut items = Vec::new();
                list_end = n;
                while list_end < self.len().min(v.top + area.height as usize) {
                    let (item, _, _) = self.parts[list_end];
                    let block = &doc.blocks[item];
                    if !matches!(block.kind, Kind::Item(_)) || block.quote != b.quote {
                        break;
                    }
                    let mut lines = Vec::new();
                    while list_end < self.len().min(v.top + area.height as usize)
                        && self.parts[list_end].0 == item
                    {
                        for frag in self.fragments(doc, list_end, 0) {
                            let indent = frag.x.saturating_sub((inner.x - area.x) as usize);
                            let mut line = frag.line(list_end, &v, self.current == Some(list_end));
                            if indent > 0 {
                                line.spans.insert(0, Span::raw(" ".repeat(indent)))
                            }
                            lines.push(line);
                        }
                        list_end += 1;
                    }
                    items.push(ListItem::new(lines));
                }
                inner.height = (list_end - n) as u16;
                f.render_widget(List::new(items), inner);
                continue;
            }
            let border =
                Panel::new().border_style(if b.code { look.code_fence } else { look.border });
            match &b.kind {
                Kind::Rule(heavy) => {
                    if self.len() > area.height as usize {
                        inner.width = inner.width.saturating_sub(1);
                    }
                    f.render_widget(
                        border.borders(Borders::TOP).border_type(if *heavy {
                            BorderType::Thick
                        } else {
                            BorderType::Plain
                        }),
                        inner,
                    );
                    continue;
                }
                Kind::Gap => continue,
                Kind::Start(_) | Kind::End => continue,
                _ => {}
            }
            if b.code && inner.width >= 5 {
                let first = n == v.top
                    || s == 0 && id > 0 && matches!(doc.blocks[id - 1].kind, Kind::Start(_));
                if first {
                    let above =
                        n > v.top && id > 0 && matches!(doc.blocks[id - 1].kind, Kind::Start(_));
                    let count = doc.blocks[id..]
                        .iter()
                        .take((area.height as usize) - y)
                        .take_while(|l| l.code)
                        .count();
                    let below = y + count < area.height as usize
                        && doc
                            .blocks
                            .get(id + count)
                            .is_some_and(|l| l.kind == Kind::End);
                    let mut sides = Borders::LEFT | Borders::RIGHT;
                    if above {
                        sides |= Borders::TOP
                    }
                    if below {
                        sides |= Borders::BOTTOM
                    }
                    let mut panel = border.borders(sides).border_type(BorderType::Rounded);
                    if above
                        && let Kind::Start(lang) = &doc.blocks[id - 1].kind
                        && !lang.is_empty()
                    {
                        panel = panel.title(format!(" {lang} "))
                    }
                    if let Some(bg) = look.code_style().bg {
                        panel = panel.style(Style::new().bg(bg))
                    }
                    f.render_widget(
                        panel,
                        Rect::new(
                            inner.x,
                            inner.y - u16::from(above),
                            inner.width,
                            count as u16 + u16::from(above) + u16::from(below),
                        ),
                    );
                }
            }
            let (left, w, offset, after) = self.window(b, s, v.x);
            if offset > 0 && left > 0 {
                f.render_widget(
                    Span::styled("‹", look.subdued),
                    Rect::new(row.x + left as u16 - 1, row.y, 1, 1),
                )
            }
            if after {
                f.render_widget(
                    Span::styled("›", look.subdued),
                    Rect::new(row.x + (left + w) as u16, row.y, 1, 1),
                )
            }
            let mut cells = Vec::new();
            let mut widths = Vec::new();
            let mut last = left;
            for frag in self.fragments(doc, n, v.x) {
                let line = frag.line(n, &v, self.current == Some(n));
                let rect = Rect::new(row.x + frag.x as u16, row.y, frag.width as u16, 1);
                match b.kind {
                    Kind::Table(_) => {
                        if last < frag.x {
                            cells.push(Cell::from(""));
                            widths.push(Constraint::Length((frag.x - last) as u16))
                        }
                        cells.push(Cell::from(line));
                        widths.push(Constraint::Length(rect.width));
                        last = frag.x + frag.width;
                    }
                    Kind::Heading(level) => {
                        let style = match level {
                            1..=3 => look.accent,
                            4 => look.base,
                            _ => look.subdued,
                        };
                        let modifier = if level == 6 {
                            Modifier::UNDERLINED
                        } else {
                            Modifier::BOLD
                        };
                        if s == 0 && rect.x > inner.x {
                            let prefix = format!("{} ", "#".repeat(level as usize));
                            f.render_widget(
                                Span::styled(prefix, style.add_modifier(modifier)),
                                Rect::new(inner.x, row.y, rect.x - inner.x, 1),
                            );
                        }
                        f.render_widget(
                            Paragraph::new(line).style(style.add_modifier(modifier)),
                            rect,
                        )
                    }
                    _ => f.render_widget(Paragraph::new(line), rect),
                }
            }
            if !cells.is_empty() {
                let mut r = Row::new(cells);
                if b.header {
                    r = r.style(look.table_header.add_modifier(Modifier::BOLD))
                }
                f.render_widget(
                    Table::new([r], widths).column_spacing(0),
                    Rect::new(row.x + left as u16, row.y, w as u16, 1),
                )
            }
        }
    }
}
impl Fragment<'_> {
    fn line(&self, n: usize, v: &Viewport<'_>, current: bool) -> Line<'static> {
        let b = self.block;
        let look = v.look;
        let r = self.range.clone();
        if b.inline.is_empty()
            && b.links.is_empty()
            && b.marks.is_empty()
            && v.find.is_empty()
            && v.selected.is_none()
        {
            return b.slice(r.start, r.end);
        }
        let mut edges = vec![r.start, r.end];
        let mut overlays = Vec::new();
        let mut add = |a: usize, z: usize, style: Style| {
            if a < r.end && z > r.start {
                edges.extend([a.max(r.start), z.min(r.end)]);
                overlays.push((a..z, style))
            }
        };
        for t in &b.inline {
            add(
                t.start,
                t.end,
                look.code_style()
                    .patch(look.accent)
                    .add_modifier(Modifier::ITALIC),
            )
        }
        for t in &b.marks {
            add(t.start, t.end, look.focus)
        }
        for (t, _) in &b.links {
            add(
                t.start,
                t.end,
                look.accent.add_modifier(Modifier::UNDERLINED),
            )
        }
        if !v.find.is_empty() {
            let context = v.find.chars().count();
            let start = b.text[..r.start]
                .char_indices()
                .rev()
                .nth(context)
                .map_or(0, |(p, _)| p);
            let end = b.text[r.end..]
                .char_indices()
                .nth(context)
                .map_or(b.text.len(), |(p, _)| r.end + p);
            for (a, z) in crate::highlights::literal_spans(&b.text[start..end], v.find) {
                add(
                    a + start,
                    z + start,
                    if current {
                        look.search.add_modifier(Modifier::BOLD)
                    } else {
                        look.search
                    },
                )
            }
        }
        if let Some((lo, hi)) = v.selected
            && n >= lo.0
            && n <= hi.0
        {
            let mut col = self.x;
            let mut selected = None;
            for (i, g) in b.text[r.clone()].grapheme_indices(true) {
                let end = col + g.width();
                if (n != lo.0 || end > lo.1) && (n != hi.0 || col <= hi.1) {
                    selected.get_or_insert(r.start + i);
                } else if let Some(a) = selected.take() {
                    add(a, r.start + i, look.selected);
                    break;
                }
                col = end;
            }
            if let Some(a) = selected {
                add(a, r.end, look.selected)
            }
        }
        if overlays.is_empty() {
            return b.slice(r.start, r.end);
        }
        edges.sort_unstable();
        edges.dedup();
        let mut line = Line::default();
        for pair in edges.windows(2) {
            let mut part = b.slice(pair[0], pair[1]);
            for (range, style) in &overlays {
                if range.contains(&pair[0]) {
                    for span in &mut part.spans {
                        span.style = span.style.patch(*style)
                    }
                }
            }
            line.spans.extend(part.spans);
        }
        line
    }
}
