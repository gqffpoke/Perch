//! Prioritize confirmation, input and panels before contextual commands.
use crate::Request;
use crate::{keys, state::*};
use crossterm::event::{KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;
use std::time::{Duration, Instant};

impl Ui {
    #[cfg(test)]
    pub fn key(&mut self, event: KeyEvent) {
        self.key_with_timing(event, None);
    }
    pub fn key_with_timing(&mut self, event: KeyEvent, decision: Option<&mut Instant>) {
        self.input_epoch = self.input_epoch.wrapping_add(1);
        self.apply_key(event, decision);
        self.reconcile_dwell();
    }
    fn apply_key(&mut self, event: KeyEvent, mut decision: Option<&mut Instant>) {
        self.dirty = true;
        let key = keys::key(event);
        macro_rules! decided {
            () => {
                if let Some(stamp) = decision.as_deref_mut() {
                    *stamp = Instant::now();
                }
            };
        }
        #[cfg(feature = "inline-images")]
        if self.image.is_some() && self.prompt.is_none() {
            decided!();
            if key == "y" {
                if let Some(url) = self.image_url.clone() {
                    self.action_on("copy", vec![], &url);
                }
            } else if key == "s" {
                let ext = self
                    .image_bytes
                    .as_deref()
                    .and_then(|b| image::guess_format(b).ok())
                    .and_then(|f| f.extensions_str().first().copied())
                    .unwrap_or("img");
                self.prompt_for("image_save", &format!("Save as .{ext} · new file only"), "");
            } else if matches!(key.as_str(), "Esc" | "q" | "Enter" | "Ctrl+c") {
                self.back(false);
            }
            return;
        }
        if !self.prefix.is_empty() && matches!(key.as_str(), "Esc" | "Ctrl+c") {
            self.prefix.clear();
            self.show_prefix = false;
            return;
        }
        if self.bulk_confirm.is_some() {
            decided!();
            match key.as_str() {
                "y" | "Y" => self.confirm_bulk(true),
                "n" | "N" | "Esc" | "q" | "Ctrl+c" | "Enter" => self.confirm_bulk(false),
                _ => {}
            }
            return;
        }
        if matches!(key.as_str(), "Esc" | "Ctrl+c")
            && self.bulk_cancel.is_some()
            && self.cancel_bulk()
        {
            return;
        }
        if key == "Ctrl+c"
            && self.prompt.is_none()
            && self.panel.is_none()
            && self.confirm.is_none()
            && self.stop_prefix(true)
        {
            decided!();
            return;
        }
        if self.fetching_list
            && (!self.detail.reader || key == "Ctrl+c")
            && self.prompt.is_none()
            && self.panel.is_none()
            && self.confirm.is_none()
            && matches!(key.as_str(), "Esc" | "Ctrl+c")
        {
            self.cancel_list();
            self.toast("List cancelled", false);
            return;
        }
        if let Some((label, action)) = self.confirm.take() {
            decided!();
            match key.as_str() {
                "y" | "Y" if action.name == "quit" => self.quit = true,
                "q" if action.name == "quit" => self.confirm = Some((label, action)),
                "y" | "Y" => self.send_action(action),

                "Esc" | "q" | "n" | "N" | "Ctrl+c" | "Enter" => {}
                _ => self.confirm = Some((label, action)),
            }
            return;
        }
        if let Some(p) = self.prompt.as_ref() {
            decided!();
            let context = match p.command.as_str() {
                "search" | "filter" | "find" => "search",
                "palette" | "command" => "command",
                _ => "input",
            };
            if self.apply_modal_binding(context, &key) {
                return;
            }
            self.edit(event, &key);
            return;
        }
        if let Some(panel) = self.panel.as_ref() {
            decided!();
            let context = if panel.kind == "help" {
                "help"
            } else {
                "dialog"
            };
            if self.apply_modal_binding(context, &key) {
                return;
            }
            self.panel_key(&key);
            return;
        }
        if self.prefix.is_empty()
            && !self.order_unavailable()
            && self.page.sources.is_empty()
            && self.page.rows.is_empty()
        {
            if key == "i" {
                self.invoke("import");
                return;
            }
            if key == "a" {
                self.invoke("feed_add");
                return;
            }
        }
        let context = self.context();
        self.activate_prefix_context(context);
        let map = self.bindings();
        let has_prefix = |key: &str| {
            map.range(key.to_owned()..)
                .take_while(|(k, _)| k.starts_with(key))
                .any(|(_, v)| v.first().is_some_and(|c| self.blocked(c).is_none()))
        };
        let seq = format!("{}{}", self.prefix, key);
        let commands = map.get(&seq).cloned();
        let partial = commands.is_none() && has_prefix(&seq);
        decided!();
        if partial {
            self.wait_for_key(seq);
            return;
        }
        self.prefix.clear();
        self.show_prefix = false;
        if let Some(commands) = commands {
            self.invoke_bindings(commands);
        } else if key == "?" && seq != "?" {
            self.invoke("help");
        } else if self.detail.reader && seq.len() == 1 && seq.chars().all(|c| c.is_ascii_digit()) {
            self.prompt_for("links", "Link number", &seq);
        }
    }
    pub(super) fn invoke_bindings(&mut self, commands: Vec<String>) -> bool {
        let mut iter = commands.into_iter();
        while let Some(command) = iter.next() {
            let before = self.pending.len();
            if !self.invoke(&command) {
                return false;
            }
            if self.sequence_stopped() {
                break;
            }
            if let Some(job) = self
                .pending
                .iter_mut()
                .skip(before)
                .find(|j| matches!(j.req, Request::Action { .. } | Request::Bulk { .. }))
            {
                if iter.len() > 0 && matches!(job.req, Request::Action { .. }) {
                    job.continuation
                        .get_or_insert_with(|| (self.input_epoch, Vec::new()))
                        .1
                        .extend(iter);
                }
                break;
            }
        }
        true
    }
    pub(super) fn sequence_stopped(&self) -> bool {
        self.quit
            || self.confirm.is_some()
            || self.bulk_confirm.is_some()
            || self.prompt.is_some()
            || self.panel.is_some()
            || self.bulk_cancel.is_some()
            || self.options.privacy_held
    }

    fn wait_for_key(&mut self, seq: String) {
        if self.prefix.is_empty() {
            self.prefix_delay = self.options.guide_delay;
            self.prefix_timeout = self.options.key_timeout;
        }
        self.prefix = seq;
        self.prefix_at = Instant::now();
        self.show_prefix = self.prefix_delay.is_zero();
    }

    fn activate_prefix_context(&mut self, context: &'static str) {
        if self.prefix_context != context {
            self.prefix.clear();
            self.show_prefix = false;
            self.prefix_context = context;
        }
    }
    fn apply_modal_binding(&mut self, context: &'static str, key: &str) -> bool {
        self.activate_prefix_context(context);
        let combined = format!("{}{key}", self.prefix);
        let previous = !self.prefix.is_empty();
        if let Some(actions) = keys::modal_binding(&self.options, context, &combined) {
            self.prefix.clear();
            self.show_prefix = false;
            self.invoke_bindings(actions);
            true
        } else if keys::modal_has_prefix(&self.options, context, &combined) {
            self.wait_for_key(combined);
            true
        } else {
            self.prefix.clear();
            self.show_prefix = false;
            previous
        }
    }
    fn edit(&mut self, event: KeyEvent, key: &str) {
        let Some(p) = self.prompt.as_mut() else {
            return;
        };
        let search = matches!(p.command.as_str(), "search" | "filter");
        match key {
            "Tab" if p.command == "feed_add" && !p.editor.value.trim().is_empty() => {
                let url = p.editor.value.trim();
                let data = if p.payload["url"] == url {
                    p.payload.clone()
                } else {
                    serde_json::json!({"url":url})
                };
                self.retry_subscription(data);
            }
            "Esc" if p.command == "feed_folder" => {
                if let Some(mut panel) = p.candidates.take() {
                    let mut data = p.payload.clone();
                    data["folder"] = p.editor.value.clone().into();
                    panel.value = data.to_string();
                    self.prompt = None;
                    self.panel = Some(panel);
                    return;
                }
                let mut data = p.payload.clone();
                data["folder"] = p.editor.value.clone().into();
                self.subscription_url_prompt(data);
            }
            "Esc" if p.command == "feed_auth" => {
                let data = p.payload.clone();
                self.subscription_url_prompt(data);
            }
            "Esc" | "Ctrl+c" => self.back(false),
            "Enter" => self.submit(),
            "Up" | "Down" if search && !self.history.is_empty() => {
                p.history = p
                    .history
                    .saturating_add_signed(if key == "Up" { -1 } else { 1 })
                    .min(self.history.len());
                p.editor =
                    keys::Editor::from(self.history.get(p.history).cloned().unwrap_or_default());
                self.edited();
            }
            "Up" | "Down" => {
                if matches!(
                    p.command.as_str(),
                    "feed_folder" | "feed_move" | "feed_auth" | "command"
                ) && (!p.explicit || (key == "Up" && p.index == 0))
                {
                    p.explicit = key == "Down" && !p.items.is_empty();
                    return;
                }
                p.explicit = true;
                p.index = p
                    .index
                    .saturating_add_signed(if key == "Up" { -1 } else { 1 })
                    .min(p.items.len().saturating_sub(1))
            }
            "Tab" | "Shift+Tab" => {
                if let Some(item) = p.items.get(p.index) {
                    if search {
                        let start = p.editor.value[..p.editor.pos]
                            .char_indices()
                            .rfind(|(_, c)| c.is_whitespace())
                            .map_or(0, |(i, c)| i + c.len_utf8());
                        if p.editor.value.len() - (p.editor.pos - start) + item.len()
                            > keys::EDITOR_MAX_BYTES
                        {
                            return;
                        }
                        p.editor.value.replace_range(start..p.editor.pos, item);
                        p.editor.pos = start + item.len();
                    } else {
                        p.editor = keys::Editor::from(
                            item.split("   ·").next().unwrap_or_default().into(),
                        );
                    }
                    self.edited();
                }
            }
            "y" | "Ctrl+y" if matches!(p.command.as_str(), "links" | "images") => {
                let url = p
                    .items
                    .get(p.index)
                    .and_then(|s| s.split_once("  "))
                    .map(|(_, u)| u.to_string());
                if let Some(url) = url {
                    self.action_on("copy", vec![], &url);
                }
            }
            _ => {
                if p.editor.edit(event) {
                    self.edited();
                }
            }
        }
    }
    pub fn edited(&mut self) {
        self.suggest();
        if self
            .prompt
            .as_ref()
            .is_some_and(|p| matches!(p.command.as_str(), "search" | "filter"))
        {
            self.stop_prefix(false);
            self.cancel_list();
            self.search_at = Some(Instant::now() + self.search_debounce());
        }
        self.dirty = true;
    }
    fn panel_key(&mut self, key: &str) {
        let Some(mut p) = self.panel.take() else {
            return;
        };
        let last = p.lines.len().saturating_sub(1);
        let step = usize::from(self.view.geo.content.height.saturating_sub(5)).max(1);
        let row = p.lines.get(p.index).map(String::as_str).unwrap_or("");
        match key {
            "Esc" if p.kind == "feed_discover" => {
                if let Ok(data) = serde_json::from_str(&p.value) {
                    self.subscription_url_prompt(data);
                }
                return;
            }
            "Esc" | "q" | "Ctrl+c" => return,
            "Home" | "g" => p.index = 0,
            "Left" | "h" => p.scroll = p.scroll.saturating_sub(12),
            "Right" | "l" => p.scroll = p.scroll.saturating_add(12),
            "End" | "G" => p.index = last,
            "k" | "Up" => p.index = p.index.saturating_sub(1),
            "j" | "Down" => p.index = (p.index + 1).min(last),
            "PageUp" | "Ctrl+u" => p.index = p.index.saturating_sub(step),
            "PageDown" | "Ctrl+d" => p.index = p.index.saturating_add(step).min(last),
            "Space" if p.kind == "tag_select" => {
                if let Some((mark, tag)) = row.split_once("] ") {
                    p.lines[p.index] = format!("[{}] {tag}", if mark == "[✓" { " " } else { "✓" });
                }
            }
            "Enter" if p.kind == "tag_select" => {
                let changes: Vec<_> = p
                    .value
                    .lines()
                    .zip(&p.lines)
                    .filter_map(|(old, new)| {
                        let (mark, name) = new.split_once("] ")?;
                        (old != new).then(|| serde_json::json!({"name":name,"add":mark=="[✓"}))
                    })
                    .collect();
                if !changes.is_empty() {
                    self.action("tag_patch", &serde_json::Value::Array(changes).to_string());
                }
                return;
            }
            "Enter" if p.kind == "context_menu" => {
                if let Some((command, _)) = row.split_once(" · ") {
                    self.invoke(command);
                }
                return;
            }
            "a" if p.kind == "tag_select" || p.kind == "tags" => {
                self.invoke("tag_add");
                return;
            }
            "e" | "m" if p.kind == "feed_settings" => {
                let Some(feed) = p.target.as_ref().and_then(|a| a.feed) else {
                    return;
                };
                let Some(index) = self.tree.iter().position(|s| s.feed == Some(feed)) else {
                    self.toast("Subscription no longer visible", true);
                    return;
                };
                self.view.focus = Focus::Feeds;
                self.nav = index;
                self.scope_at = None;
                self.invoke(if key == "e" {
                    "feed_set"
                } else {
                    "feed_apply_move"
                });
                return;
            }
            "e" if matches!(p.kind.as_str(), "settings" | "recovery") => {
                self.invoke("config_set");
                return;
            }
            "R" if matches!(p.kind.as_str(), "settings" | "recovery") => {
                self.invoke("reload");
                return;
            }
            "a" if p.kind == "rules" => {
                self.invoke("rule_apply");
                return;
            }
            "t" if p.kind == "rules" => {
                self.invoke("rule_test");
                return;
            }
            "c" if p.kind == "backups" => {
                self.invoke("backup_create");
                return;
            }
            "Enter" if p.kind == "import_preview" || p.kind == "rule_test" => {
                let name = if p.kind == "import_preview" {
                    "import"
                } else {
                    "rule_apply"
                };
                self.send_action(Action {
                    name: name.into(),
                    ids: p
                        .target
                        .as_ref()
                        .map_or_else(|| self.ids(), |t| t.ids.clone()),
                    feed: p
                        .target
                        .as_ref()
                        .map_or_else(|| self.source_feed(), |t| t.feed),
                    value: p.value,
                });
                return;
            }
            "Enter" if p.title == "Available feeds" => {
                if !row.is_empty() {
                    let mut original = serde_json::from_str::<serde_json::Value>(&p.value)
                        .ok()
                        .filter(|v| v.is_object())
                        .unwrap_or_else(|| serde_json::json!({"url":p.value}));
                    if original["expected_candidate"] != row {
                        original["folder"] =
                            p.previous_folders.get(p.index).cloned().flatten().into();
                    }
                    original["candidate"] = (p.index + 1).into();
                    original["expected_candidate"] = row.into();
                    if p.kind == "feed_discover" {
                        self.place_subscription(original);
                        if let Some(prompt) = &mut self.prompt {
                            prompt.candidates = Some(p);
                        }
                    } else {
                        self.action_on("feed_add", vec![], &original.to_string());
                    }
                }
                return;
            }
            "r" if p.kind == "backups" => {
                self.invoke("backup_restore");
                return;
            }
            "Enter" if p.kind == "feed_search" => {
                if let Some(id) = row
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<i64>().ok())
                {
                    if let Some(src) = self.page.sources.iter().find(|s| s.feed == Some(id)) {
                        for depth in 1..=src.path.len() {
                            self.collapsed.remove(&src.path[..depth]);
                        }
                        self.rebuild_tree();
                    }
                    if let Some(idx) = self.tree.iter().position(|s| s.feed == Some(id)) {
                        self.scope(idx);
                    } else if let Some(src) = self.page.sources.iter().find(|s| s.feed == Some(id))
                    {
                        self.source = src.clone();
                        self.filter.clear();
                        self.rebuild();
                    }
                    self.view.focus = Focus::Articles;
                    return;
                }
            }
            "Enter" if p.kind == "notifications" => {
                if let Some(id) = row
                    .split_whitespace()
                    .find_map(|s| s.strip_prefix('#')?.parse::<i64>().ok())
                {
                    self.open_notice(id);
                    return;
                }
            }
            ":" | "Ctrl+p" => {
                self.invoke("palette");
                return;
            }
            _ => {}
        }
        self.panel = Some(p);
    }
    pub fn mouse(&mut self, e: MouseEvent) {
        if self.view.mouse && e.kind != MouseEventKind::Moved && !self.prefix.is_empty() {
            self.prefix.clear();
            self.show_prefix = false;
            self.dirty = true;
        }
        if e.kind != MouseEventKind::Moved {
            self.input_epoch = self.input_epoch.wrapping_add(1);
        }
        self.apply_mouse(e);
        self.reconcile_dwell();
    }
    fn apply_mouse(&mut self, e: MouseEvent) {
        if !self.view.mouse
            || self.confirm.is_some()
            || self.bulk_confirm.is_some()
            || self.prompt.is_some()
        {
            return;
        }
        #[cfg(feature = "inline-images")]
        if self.image.is_some() {
            return;
        }
        let geo = self.view.geo;
        let hover = geo.divider(e.column, e.row);
        if e.kind == MouseEventKind::Moved {
            if self.panel.is_none() && self.hover != hover {
                self.hover = hover;
                self.dirty = true;
            }
            return;
        }
        self.hover = hover;
        self.dirty = true;
        let pos = Position::new(e.column, e.row);
        let list = geo.feeds.contains(pos) || geo.articles.contains(pos);
        let distance = self
            .options
            .config
            .pointer(if list {
                "/ui/mouse/list_scroll_lines"
            } else {
                "/ui/mouse/scroll_lines"
            })
            .and_then(|v| v.as_u64())
            .unwrap_or(if list { 1 } else { 3 })
            .min(1000) as isize;
        let wheel = match e.kind {
            MouseEventKind::ScrollDown => distance,
            MouseEventKind::ScrollUp => -distance,
            _ => 0,
        };
        if self.panel.is_some() {
            if wheel != 0 {
                self.panel_key(if wheel > 0 { "Down" } else { "Up" });
            }
            return;
        }
        if wheel != 0 {
            self.last_click = None;
            self.detail.pressed_url = false;
            if geo.feeds.contains(pos) {
                self.move_nav(self.nav.saturating_add_signed(wheel));
            } else if geo.articles.contains(pos) {
                self.article_move(wheel, false);
            } else if geo.preview.contains(pos) {
                self.scroll(wheel);
            }
            return;
        }
        let at = Instant::now();
        let x = e.column;
        let y = e.row;
        let double = e.modifiers.is_empty()
            && self.last_click.is_some_and(|(xx, yy, t)| {
                xx == x && yy == y && at.duration_since(t) < Duration::from_millis(400)
            });
        if e.kind == MouseEventKind::Down(MouseButton::Left) {
            self.detail.pressed_link = None;
            self.detail.pressed_url = false;
            self.last_click = if double || !e.modifiers.is_empty() {
                None
            } else {
                Some((x, y, at))
            };
            self.drag = hover;
            if geo.preview.contains(pos) && !self.detail.reader {
                self.view.focus = Focus::Preview;
            }
            if geo.url.contains(pos) {
                self.detail.pressed_url = true;
                return;
            }
            if !geo.thumb.is_empty()
                && x == geo.thumb.x
                && (geo.body.y..geo.body.bottom()).contains(&y)
            {
                if geo.thumb.contains(pos) {
                    self.drag = "thumb";
                    self.thumb_offset = y - geo.thumb.y;
                } else {
                    let page = geo.body.height as isize;
                    self.scroll(if y < geo.thumb.y { -page } else { page });
                }
                return;
            }
            if !self.drag.is_empty() {
                if double {
                    self.invoke("reset_width");
                    self.drag = "";
                }
                return;
            }
        }
        if e.kind == MouseEventKind::Drag(MouseButton::Left) {
            if self.drag == "articles" && !geo.articles.contains(pos) {
                return;
            }
            self.last_click = None;
            self.detail.pressed_url = false;
            let fraction =
                |n: u16, d: u16| ((u32::from(n) * 100 / u32::from(d.max(1))) as u16).clamp(5, 90);
            match self.drag {
                "thumb" => {
                    let travel = geo.body.height.saturating_sub(geo.thumb.height).max(1);
                    let pos = y.saturating_sub(geo.body.y + self.thumb_offset).min(travel);
                    let max = self
                        .detail
                        .layout
                        .estimate(&self.detail.doc)
                        .saturating_sub(geo.body.height as usize);
                    let to = max.saturating_mul(pos as usize) / travel as usize;
                    self.scroll(to as isize - self.detail.top as isize);
                    return;
                }
                "side" => {
                    self.view.fixed_side = None;
                    self.view.side = fraction(x, geo.content.width);
                    return;
                }
                "right" => {
                    self.view.fixed_right = None;
                    self.view.right =
                        fraction(geo.content.right().saturating_sub(x), geo.content.width);
                    return;
                }
                "bottom" => {
                    self.view.bottom =
                        fraction(geo.content.bottom().saturating_sub(y), geo.content.height);
                    return;
                }
                "text" | "selecting" => {
                    self.drag = "selecting";
                    if let Some((point, _)) = self.detail.pressed_link.take() {
                        self.detail.selection = Some((point, point))
                    }
                    if let Some((_, to)) = &mut self.detail.selection {
                        *to = (
                            self.detail.top + usize::from(y.saturating_sub(geo.body.y)),
                            usize::from(x.saturating_sub(geo.body.x)),
                        );
                    }
                    return;
                }
                "articles" => {}
                _ => return,
            }
        } else if !matches!(e.kind, MouseEventKind::Down(_)) {
            if matches!(e.kind, MouseEventKind::Up(_)) {
                if std::mem::take(&mut self.detail.pressed_url)
                    && e.kind == MouseEventKind::Up(MouseButton::Left)
                    && geo.url.contains(pos)
                {
                    self.invoke("open");
                }
                if let Some((_, id)) = self.detail.pressed_link.take()
                    && self.drag == "text"
                    && e.kind == MouseEventKind::Up(MouseButton::Left)
                    && geo.body.contains(pos)
                    && self.detail.layout.link_at(
                        &self.detail.doc,
                        (
                            self.detail.top + usize::from(y - geo.body.y),
                            usize::from(x - geo.body.x),
                        ),
                        self.detail.x,
                    ) == Some(id)
                    && let Some(link) = self.detail.doc.links.get(id - 1)
                {
                    let url = link.url.clone();
                    self.action_on("open_url", vec![], &url);
                }
                if self.drag == "articles" {
                    self.anchor = None;
                }
                self.drag = "";
            }
            return;
        }
        if geo.feeds.contains(pos) && y > geo.feeds.y {
            self.view.focus = Focus::Feeds;
            let idx = self.view.nav_top + usize::from(y - geo.feeds.y - 1);
            if idx < self.tree.len() {
                self.scope(idx);
            }
        } else if geo.articles.contains(pos) && y > geo.articles.y {
            self.view.focus = Focus::Articles;
            let idx = self.view.top + usize::from(y - geo.articles.y - 1) / self.view.density;
            if idx >= self.page.rows.len() {
                return;
            }
            if e.kind == MouseEventKind::Down(MouseButton::Left) {
                self.drag = "articles";
                let shift = e.modifiers.contains(KeyModifiers::SHIFT);
                let ctrl = e.modifiers.contains(KeyModifiers::CONTROL);
                let base = self
                    .pointer_anchor
                    .and_then(|(id, rank, snap)| {
                        if snap.is_some() && snap == self.page.snapshot {
                            if rank
                                .checked_sub(self.offset)
                                .and_then(|i| self.page.rows.get(i))
                                .is_some_and(|r| r.removed || r.id != id)
                            {
                                None
                            } else {
                                Some(rank)
                            }
                        } else {
                            self.page
                                .rows
                                .iter()
                                .position(|r| r.id == id && !r.removed)
                                .map(|i| {
                                    if self.page.snapshot.is_some() {
                                        self.offset + i
                                    } else {
                                        i
                                    }
                                })
                        }
                    })
                    .unwrap_or_else(|| self.selection_start());
                if !ctrl {
                    let previous = self.pointer_anchor;
                    self.clear_selection();
                    if shift {
                        self.pointer_anchor = previous;
                    }
                }
                if shift {
                    self.dwell.cancel();
                    self.anchor = Some(base);
                } else {
                    if ctrl
                        && self.selected_count() == 0
                        && let Some((id, _, _)) = self.pointer_anchor
                    {
                        if self.page.snapshot.is_some() {
                            self.included.insert(base);
                        } else if self.page.rows.get(base).is_some_and(|r| r.id == id) {
                            self.picked.insert(id);
                        }
                    }
                    let rank = if self.page.snapshot.is_some() {
                        self.offset + idx
                    } else {
                        idx
                    };
                    self.pointer_anchor = Some((self.page.rows[idx].id, rank, self.page.snapshot));
                }
            }
            if e.kind == MouseEventKind::Drag(MouseButton::Left) && self.anchor.is_none() {
                self.anchor = Some(self.selection_start());
            }
            if e.kind == MouseEventKind::Drag(MouseButton::Left) || !e.modifiers.is_empty() {
                self.dwell.cancel();
            }
            let additive = e
                .modifiers
                .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT);
            if additive && let Some(base) = self.anchor.take() {
                self.select_index(idx);
                self.add_pointer_range(base);
            } else {
                self.select_index(idx);
            }
            if e.kind == MouseEventKind::Down(MouseButton::Left) && e.modifiers.is_empty() {
                self.select_for_dwell(at);
            }
            if e.kind == MouseEventKind::Down(MouseButton::Left)
                && e.modifiers.contains(KeyModifiers::CONTROL)
                && !additive
            {
                self.toggle_selected();
                if self.selected_count() == 0 {
                    self.clear_selection();
                }
            }
            if e.kind == MouseEventKind::Down(MouseButton::Left) && double {
                self.open_reader();
            }
        } else if geo.preview.contains(pos) {
            if !self.detail.reader {
                self.view.focus = Focus::Preview;
            }
            if geo.body.contains(pos) && e.kind == MouseEventKind::Down(MouseButton::Left) {
                let row = self.detail.top + usize::from(y - geo.body.y);
                self.drag = "text";
                let point = (row, usize::from(x - geo.body.x));
                if let Some(id) = self
                    .detail
                    .layout
                    .link_at(&self.detail.doc, point, self.detail.x)
                {
                    self.detail.pressed_link = Some((point, id));
                } else {
                    self.detail.selection = Some((point, point))
                }
            }
        }
        if e.kind == MouseEventKind::Down(MouseButton::Middle) {
            self.invoke("open");
        }
        if e.kind == MouseEventKind::Down(MouseButton::Right) {
            self.show_context_menu();
        }
    }
}
