//! Incremental display rows and source coordinates shared by rendering and input.
mod widgets;
use super::*;
pub(crate) use widgets::Viewport;
/// Visible row and display column in the laid-out document.
pub(crate) type TextPoint = (usize, usize);

#[derive(Debug, Default)]
pub(crate) struct Layout {
    width: usize,
    parts: Vec<(usize, usize, usize)>,
    /// Byte offset inside a partially wrapped block, always on a grapheme.
    cursor: usize,
    next: usize,
    // Table parts point into these sparse cell fragments, other parts into UTF-8.
    cells: Vec<(usize, Range<usize>)>,
    // Keep only columns with unconsumed text in a tall table row.
    remaining: Vec<(usize, usize)>,
    pub current: Option<usize>,
}
pub(crate) fn wrap_end(text: &str, start: usize, width: usize) -> usize {
    let mut cols = 0;
    let mut word = None;
    for (i, cluster) in text[start..].grapheme_indices(true) {
        if cluster == "\n" {
            return start + i + 1;
        }
        let width_here = cluster.width();
        let at = start + i;
        if cols != 0 && cols + width_here > width {
            // Break before a word rather than cutting Latin text.
            // Keep full-width scripts and long URLs readable by
            // falling back to a grapheme boundary.
            return if cluster.is_ascii() && !cluster.trim().is_empty() {
                word.unwrap_or(at)
            } else {
                at
            };
        }
        if cluster.trim().is_empty() || width_here == 2 {
            word = Some(at + cluster.len());
        }
        cols += width_here;
    }
    text.len()
}
impl Block {
    fn inset(&self, width: usize, start: usize) -> usize {
        let quote = self.quote.min(width.saturating_sub(6) / 2) * 2;
        let extra = match self.kind {
            Kind::Heading(level) => (level as usize + 1).min(width.saturating_sub(quote + 3)),
            Kind::Item(n) if start > 0 && n + quote + 3 < width => n,
            _ if self.code && width >= quote + 10 => 2,
            _ if self.code && width >= quote + 5 => 1,
            _ => 0,
        };
        quote + extra
    }
    fn available(&self, width: usize, start: usize) -> usize {
        let left = self.inset(width, start);
        let right = if self.code {
            left - self.quote.min(width.saturating_sub(6) / 2) * 2
        } else {
            0
        };
        width.saturating_sub(left + right).max(1)
    }
    fn column(&self, width: usize) -> usize {
        if let Kind::Table(n) = self.kind {
            (self.available(width, 0) + 1)
                .checked_div(n)
                .unwrap_or_default()
                .saturating_sub(1)
                .max(5)
        } else {
            0
        }
    }
}
struct Fragment<'a> {
    block: &'a Block,
    range: Range<usize>,
    x: usize,
    width: usize,
}
impl Layout {
    pub fn ensure(&mut self, doc: &Document, width: usize, until: usize) {
        let width = width.max(1);
        if self.width != width {
            self.parts.clear();
            self.cells.clear();
            self.remaining.clear();
            self.current = None;
            self.cursor = 0;
            self.next = 0;
            self.width = width;
        }
        while self.next < doc.blocks.len() && self.parts.len() < until {
            let block = &doc.blocks[self.next];
            if let Kind::Table(_) = block.kind {
                let w = block.column(width);
                if self.remaining.is_empty() {
                    self.remaining
                        .extend((0..block.cells.len()).map(|col| (col, 0)));
                }
                let s = self.cells.len();
                self.remaining.retain_mut(|(col, start)| {
                    let text = &block.cells[*col].text;
                    let end = wrap_end(text, *start, w);
                    self.cells.push((*col, *start..end));
                    *start = end;
                    end < text.len()
                });
                self.parts.push((self.next, s, self.cells.len()));
                if self.remaining.is_empty() {
                    self.next += 1
                }
                continue;
            }
            let text = &block.text;
            let start = self.cursor;
            let mut end = text.len();
            if !block.code {
                end = wrap_end(text, start, block.available(width, start));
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

    pub fn estimate(&self, doc: &Document) -> usize {
        if self.next >= doc.blocks.len() {
            return self.len();
        }
        let remaining = doc.blocks.len() - self.next;
        let partial = if self.cursor > 0 {
            (doc.blocks[self.next].text.len() - self.cursor) / self.width.max(1)
        } else {
            0
        };
        self.len().saturating_add(remaining).saturating_add(partial)
    }
    pub fn reflow(&mut self, doc: &Document, width: usize, top: usize, height: usize) -> usize {
        if self.width == width {
            return top;
        }
        let anchor = self.parts.get(top).copied();
        let table_anchor = anchor.and_then(|(id, s, e)| {
            if matches!(doc.blocks[id].kind, Kind::Table(_)) {
                self.cells[s..e].first().map(|(col, r)| (*col, r.start))
            } else {
                None
            }
        });
        self.ensure(doc, width, height + 30);
        if let Some((id, byte, _)) = anchor {
            while self.next < doc.blocks.len()
                && (self.next < id
                    || (self.next == id
                        && self.cursor <= byte
                        && !matches!(doc.blocks[id].kind, Kind::Table(_))))
            {
                self.ensure(doc, width, self.len() + 32)
            }
            if let Some((col, byte)) = table_anchor {
                let mut n = self.parts.partition_point(|&(i, _, _)| i < id);
                loop {
                    if self.parts.len() <= n {
                        self.ensure(doc, width, n + 1)
                    }
                    let Some(&(i, s, e)) = self.parts.get(n) else {
                        break;
                    };
                    if i != id {
                        break;
                    }
                    if self.cells[s..e]
                        .iter()
                        .any(|(c, r)| *c == col && (r.contains(&byte) || r.start == byte))
                    {
                        return n;
                    }
                    n += 1;
                }
            }
            let n = self.parts.partition_point(|&(b, s, _)| {
                b < id || (b == id && s <= byte && !matches!(doc.blocks[id].kind, Kind::Table(_)))
            });
            return if matches!(doc.blocks[id].kind, Kind::Table(_)) {
                n
            } else {
                n.saturating_sub(1)
            };
        }
        top
    }
    fn window(&self, b: &Block, start: usize, x: usize) -> (usize, usize, usize, bool) {
        let width = b.available(self.width, start);
        let extent = match b.kind {
            Kind::Table(n) => n.saturating_mul(b.column(self.width) + 1).saturating_sub(1),
            _ => b.extent,
        };
        let mut left = b.inset(self.width, start);
        if width < 4 {
            return (left, width, x.min(extent.saturating_sub(width)), false);
        }
        if extent <= width {
            return (left, width, 0, false);
        }
        let offset = x.min(extent - width + 1);
        let before = usize::from(offset > 0);
        left += before;
        let after = offset + width - before < extent;
        (left, width - before - usize::from(after), offset, after)
    }
    fn fragments<'a>(&self, doc: &'a Document, n: usize, x: usize) -> Vec<Fragment<'a>> {
        let (i, s, e) = self.parts[n];
        let b = &doc.blocks[i];
        let (left, width, offset, _) = self.window(b, s, x);
        let mut out = Vec::new();
        let mut append = |cell: &'a Block, r: Range<usize>, col: usize, w: usize| {
            if col + w <= offset || col >= offset + width {
                return;
            }
            let skip = offset.saturating_sub(col);
            let pos = col.saturating_sub(offset);
            let room = (w - skip).min(width - pos);
            let content = cell.text[r.clone()].trim_end_matches('\n');
            let piece = if skip == 0 && !cell.code {
                content
            } else {
                clip(content, skip, room)
            };
            let piece = if matches!(b.kind, Kind::Table(_)) {
                clip(piece, 0, room)
            } else {
                piece
            };
            let a = piece.as_ptr() as usize - cell.text.as_ptr() as usize;
            out.push(Fragment {
                block: cell,
                range: a..a + piece.len(),
                x: left + pos,
                width: room,
            });
        };
        if matches!(b.kind, Kind::Table(_)) {
            let w = b.column(self.width);
            for (col, r) in &self.cells[s..e] {
                append(&b.cells[*col], r.clone(), col * (w + 1), w)
            }
        } else {
            append(b, s..e, 0, width + offset)
        }
        out
    }
    pub fn link_at(&self, doc: &Document, point: TextPoint, x: usize) -> Option<usize> {
        self.parts.get(point.0)?;
        for f in self.fragments(doc, point.0, x) {
            let mut col = f.x;
            for (i, g) in f.block.text[f.range.clone()].grapheme_indices(true) {
                if (col..col + g.width()).contains(&point.1) {
                    return f
                        .block
                        .links
                        .iter()
                        .find(|(r, _)| r.contains(&(f.range.start + i)))
                        .map(|p| p.1);
                }
                col += g.width()
            }
        }
        None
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
                let block = &doc.blocks[b];
                let matches = |cell: &Block, s: usize, e: usize| {
                    let extra = cell.text[e..]
                        .chars()
                        .take(needle.chars().count().saturating_sub(1))
                        .collect::<String>();
                    let boundary = perch_core::normalize(&cell.text[s..e]).len();
                    perch_core::normalize(&format!("{}{extra}", &cell.text[s..e]))
                        .find(&needle)
                        .is_some_and(|p| p < boundary)
                };
                if matches!(block.kind, Kind::Table(_)) {
                    self.cells[s..e]
                        .iter()
                        .any(|(c, r)| matches(&block.cells[*c], r.start, r.end))
                } else {
                    matches(block, s, e)
                }
            })
    }
    pub fn copy_range(
        &self,
        doc: &Document,
        first: TextPoint,
        last: TextPoint,
        code_x: usize,
    ) -> String {
        let mut text = String::new();
        let mut previous = None;
        let mut columns = std::collections::BTreeMap::<usize, String>::new();
        for n in first.0..self.len().min(last.0.saturating_add(1)) {
            let id = self.parts[n].0;
            let b = &doc.blocks[id];
            if matches!(
                b.kind,
                Kind::Start(_) | Kind::End | Kind::Rule(_) | Kind::Gap
            ) {
                continue;
            }
            if previous != Some(id) && !columns.is_empty() {
                text.push_str(
                    &std::mem::take(&mut columns)
                        .into_values()
                        .collect::<Vec<_>>()
                        .join("\t"),
                );
            }
            let mut row = String::new();
            for frag in self.fragments(doc, n, code_x) {
                let mut col = frag.x;
                let mut cell = String::new();
                for (i, g) in frag.block.text[frag.range.clone()].grapheme_indices(true) {
                    let end = col + g.width();
                    if (n != first.0 || end > first.1)
                        && (n != last.0 || col <= last.1)
                        && !frag
                            .block
                            .hidden
                            .iter()
                            .any(|r| r.contains(&(frag.range.start + i)))
                    {
                        cell.push_str(g)
                    }
                    col = end;
                }
                if matches!(b.kind, Kind::Table(_)) {
                    if frag.block.text[frag.range.end..].starts_with('\n') {
                        cell.push('\n')
                    }
                    if !cell.is_empty() {
                        columns.entry(frag.x).or_default().push_str(&cell)
                    }
                    continue;
                }
                if !cell.is_empty() {
                    if !row.is_empty() {
                        row.push('\t')
                    }
                    row.push_str(&cell)
                }
            }
            if row.is_empty() && !b.text.is_empty() {
                continue;
            }
            if previous.is_some_and(|p| p != id) {
                text.push('\n')
            }
            text.push_str(&row);
            previous = Some(id);
        }
        text.push_str(&columns.into_values().collect::<Vec<_>>().join("\t"));
        text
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
