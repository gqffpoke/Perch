//! Commands are classified centrally so read-only sessions cannot gain writes
//! through a custom shortcut, palette entry or mouse action.
use crate::{
    keys::{self, Editor},
    state::*,
    *,
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

fn writable(name: &str) -> bool {
    !matches!(
        name,
        "copy"
            | "copy_articles"
            | "focus"
            | "open_url"
            | "details"
            | "diagnostics"
            | "notifications"
            | "settings"
            | "rules"
            | "rule_test"
            | "tags"
            | "feed_info"
            | "feed_settings"
            | "feed_search"
            | "backups"
            | "image"
            | "reload"
            | "import_preview"
    )
}
fn disabled(name: &str, ui: &Ui) -> Option<&'static str> {
    if matches!(
        name,
        "select_all"
            | "list_read"
            | "list_unread"
            | "older_read"
            | "feed_read"
            | "all_read"
            | "rule_apply"
    ) && ui.order_unavailable()
    {
        Some("Wait for a complete list or use R to retry")
    } else if ui.options.read_only
        && matches!(
            name,
            "undo"
                | "redo"
                | "toggle_read"
                | "read"
                | "star"
                | "later"
                | "hide"
                | "feed_add"
                | "delete"
                | "forget"
                | "backup_create"
                | "import"
                | "config_set"
                | "rule_apply"
        )
    {
        Some("Read-only profile")
    } else if ui.current().is_none()
        && !(name == "reader" && ui.view.focus == Focus::Feeds)
        && matches!(
            name,
            "reader"
                | "read"
                | "open"
                | "delete"
                | "forget"
                | "toggle_read"
                | "star"
                | "later"
                | "hide"
                | "tag_add"
                | "copy_body"
                | "details"
        )
    {
        Some("No article selected")
    } else {
        None
    }
}

impl Ui {
    pub fn bindings(&self) -> &keys::Table {
        let mode = if self.detail.reader {
            2
        } else if self.anchor.is_some() {
            1
        } else {
            0
        };
        self.key_tables.table(self.view.focus as usize, mode)
    }
    pub fn context(&self) -> &'static str {
        if self.detail.reader {
            "reader"
        } else if self.anchor.is_some() {
            "visual"
        } else {
            match self.view.focus {
                Focus::Feeds => "feeds",
                Focus::Articles => "articles",
                Focus::Preview => "preview",
            }
        }
    }
    pub fn send_action(&mut self, action: Action) {
        if matches!(
            action.name.as_str(),
            "feed_read" | "all_read" | "rule_apply"
        ) && self.bulk_unavailable()
        {
            return;
        }
        if self.options.read_only && writable(&action.name) {
            self.toast("This profile is read-only", true);
            return;
        }
        if (self.options.privacy_held
            && !matches!(
                action.name.as_str(),
                "config_set" | "reload" | "settings" | "diagnostics" | "focus" | "browse_cancel"
            ))
            || (self.options.recovery.is_some()
                && writable(&action.name)
                && action.name != "config_set")
        {
            self.toast("Reload valid settings first", true);
            return;
        }
        if self.pending.len() >= 32 {
            self.toast("Busy · wait for queued operations", true);
            return;
        }
        #[cfg(feature = "inline-images")]
        if action.name == "image_save" {
            if let Some(bytes) = self.image_bytes.clone() {
                self.queue(Job {
                    req: Request::SaveImage(ImageSave {
                        path: action.value,
                        bytes,
                        privacy_epoch: self.options.privacy_epoch,
                    }),
                    serial: self.preview_serial,
                    ..Default::default()
                });
            } else {
                self.toast("No image to save", true);
            }
            return;
        }
        self.dwell_action(&action);
        let req = action.request();
        let mut job = Job {
            req,
            ..Default::default()
        };
        #[cfg(feature = "inline-images")]
        if action.name == "image" {
            job.size = self.view.geo.content.as_size();
            job.protocol = self
                .options
                .config
                .pointer("/reader/images/protocol")
                .and_then(|v| v.as_str())
                .unwrap_or("auto")
                .into();
        }
        job.serial = self.preview_serial;
        self.queue(job);
    }
    pub fn action_on(&mut self, name: &str, ids: Vec<i64>, value: &str) {
        self.send_action(Action {
            name: name.into(),
            ids,
            feed: self.source_feed(),
            value: value.into(),
        });
    }
    pub fn action(&mut self, name: &str, value: &str) {
        if let Some(snapshot) = self.page.snapshot
            && self.selected_count() > 0
            && matches!(
                name,
                "read"
                    | "unread"
                    | "star"
                    | "unstar"
                    | "later"
                    | "unlater"
                    | "hide"
                    | "unhide"
                    | "hide_read"
                    | "tag_add"
                    | "tag_remove"
                    | "tag_patch"
                    | "delete"
                    | "forget"
            )
        {
            self.request_bulk(
                snapshot,
                self.selection_descriptor(),
                name,
                value,
                BulkPhase::Preview,
            );
        } else {
            self.action_on(name, self.ids(), value);
        }
    }
    fn ask(&mut self, name: &str, value: &str, label: impl Into<String>) {
        self.confirm = Some((
            label.into(),
            Action {
                name: name.into(),
                ids: self.ids(),
                feed: self.source_feed(),
                value: value.into(),
            },
        ));
    }
    pub fn open_reader(&mut self) {
        self.dwell.cancel();
        self.pending_feed_switch = None;
        self.clear_deferred_browse();
        let Some(row) = self.current() else { return };
        let id = row.id;
        let mark = !row.read || row.unconfirmed;
        self.detail.reader = true;
        self.detail.top = 0;
        self.detail.x = 0;
        if self.detail.value.is_none() {
            self.preview_at = Some(Instant::now());
        }
        if mark
            && !self.options.read_only
            && !self.options.privacy_held
            && self.options.recovery.is_none()
        {
            self.action_on("view", vec![id], "");
        }
    }
    pub fn select_index(&mut self, n: usize) {
        self.pending_feed_switch = None;
        if self.page.rows.is_empty() {
            return;
        }
        self.clear_deferred_browse();
        self.index = n.min(self.page.rows.len() - 1);
        self.update_range();
        self.selected();
    }
    pub fn article_move(&mut self, delta: isize, open: bool) {
        self.pending_feed_switch = None;
        if self.detail.spotlight.take().is_some() {
            self.selected();
            return;
        }
        if self.page.rows.is_empty() {
            return;
        }
        let target = self
            .offset
            .saturating_add(self.index)
            .saturating_add_signed(delta);
        let before = self.current().map(|row| row.id);
        self.move_article_to(target, open);
        self.dwell_move(before);
    }
    pub fn move_article_to(&mut self, target: usize, open: bool) {
        if self.page.rows.is_empty() {
            return;
        }
        let target = target.min(self.page.total.unwrap_or(usize::MAX).saturating_sub(1));
        if (self.offset..self.offset + self.page.rows.len()).contains(&target) {
            let idx = target - self.offset;
            if self.index != idx {
                self.select_index(idx);
                if open {
                    self.open_reader();
                }
            }
        } else if !self.defer_browse(DeferredBrowse::Rank { target, read: open })
            && (target < self.offset || self.page.rows.len() >= PAGE)
        {
            self.list(target / PAGE * PAGE, target % PAGE, true);
            self.read_next = open;
        }
    }
    pub fn move_nav(&mut self, n: usize) {
        self.pending_feed_switch = None;
        self.nav = n.min(self.tree.len().saturating_sub(1));
        self.scope_at = Some(Instant::now() + Duration::from_millis(125));
    }
    fn branch(&mut self, right: bool) {
        let Some(src) = self.tree.get(self.nav) else {
            return;
        };
        let mut path = src.path.clone();
        if src.feed.is_none() && src.query.starts_with("folder:") {
            path.push(src.title.clone());
            let changed = if right {
                self.collapsed.remove(&path)
            } else {
                self.collapsed.insert(path.clone())
            };
            if changed {
                let selected = self.nav;
                self.rebuild_tree();
                self.move_nav(selected);
                return;
            }
            if right {
                self.move_nav(self.nav + 1);
                return;
            }
            path.pop();
        }
        if !right && !path.is_empty() {
            let query = format!("folder:{}", quoted(&path.join("/")));
            if let Some(i) = self.tree.iter().position(|s| s.query == query) {
                self.move_nav(i);
            }
        } else if right {
            self.view.focus = Focus::Articles;
        }
    }
    pub fn scroll(&mut self, delta: isize) {
        let area = self.view.geo.body;
        let height = usize::from(area.height).max(1);
        let target = self.detail.top.saturating_add_signed(delta);
        self.detail.layout.ensure(
            &self.detail.doc,
            area.width.into(),
            target.saturating_add(height),
        );
        self.detail.top = target.min(self.detail.layout.len().saturating_sub(height));
    }
    fn movement(&mut self, cmd: &str) {
        let body = self.detail.reader || self.view.focus == Focus::Preview;
        let side = !body && self.view.focus == Focus::Feeds;
        let step = if body {
            usize::from(self.view.geo.body.height)
        } else if side {
            usize::from(self.view.geo.feeds.height.saturating_sub(1))
        } else {
            self.view.step()
        }
        .max(1);
        let amount = match cmd {
            "first" => -isize::MAX,
            "last" => isize::MAX,
            "move_next" => 1,
            "move_previous" => -1,
            "half_down" => (step / 2).max(1) as isize,
            "half_up" => -((step / 2).max(1) as isize),
            "page_down" => step as isize,
            _ => -(step as isize),
        };
        if body {
            self.scroll(amount);
        } else if side {
            self.move_nav(self.nav.saturating_add_signed(amount));
        } else if cmd == "last" && self.order_unavailable() {
            self.toast(
                if self.browse_building() {
                    "End is available when the total is known"
                } else {
                    "List incomplete · R Retry"
                },
                false,
            );
        } else if cmd == "last" && self.page.total.is_none() && self.page.rows.len() >= PAGE {
            let before = self.current().map(|row| row.id);
            self.list(self.offset + PAGE, usize::MAX, true);
            self.dwell_move(before);
        } else {
            self.article_move(amount, false);
        }
    }
    fn next_matching(&mut self, name: &str) {
        let reverse = name.starts_with("previous");
        if self.detail.reader && !self.detail.find.is_empty() {
            let start = if reverse && self.detail.top == 0 {
                self.detail.layout.len().saturating_sub(1)
            } else {
                self.detail
                    .top
                    .saturating_add_signed(if reverse { -1 } else { 1 })
            };
            self.find_in_document(start, reverse);
            return;
        }
        if name.ends_with("feed") {
            self.move_unread_feed(reverse);
            return;
        }
        let seek = Seek {
            reverse,
            updates: name.ends_with("update"),
            reader: self.detail.reader,
        };
        let found = if reverse {
            self.page.rows[..self.index]
                .iter()
                .rposition(|r| seek.matches(r))
        } else {
            self.page
                .rows
                .iter()
                .enumerate()
                .skip(self.index + 1)
                .find(|(_, r)| seek.matches(r))
                .map(|(i, _)| i)
        };
        let before = self.current().map(|row| row.id);
        if let Some(index) = found {
            self.select_index(index);
            if seek.reader {
                self.open_reader();
            }
        } else {
            self.seek_page(seek, self.offset, self.page.rows.len(), self.page.total);
        }
        self.dwell_move(before);
    }
    pub fn move_unread_feed(&mut self, reverse: bool) {
        if self.replacing_list || self.page.unread_counts_pending {
            self.clear_deferred_browse();
            self.pending_feed_switch = Some(reverse);
            self.toast("Counting unread articles by feed… · Esc Cancel", false);
            return;
        }
        let n = self.tree.len();
        for d in 1..n {
            let i = if reverse {
                (self.nav + n - d) % n
            } else {
                (self.nav + d) % n
            };
            if self.tree[i].feed.is_some() && self.tree[i].unread > 0 {
                self.scope(i);
                return;
            }
        }
        self.toast("No other unread feed", false);
    }

    fn find_in_document(&mut self, start: usize, reverse: bool) {
        self.detail.layout.ensure(
            &self.detail.doc,
            self.view.geo.body.width.into(),
            usize::MAX,
        );
        if let Some(n) =
            self.detail
                .layout
                .find(&self.detail.doc, &self.detail.find, start, reverse)
        {
            self.detail.top = n;
        } else {
            self.toast("Text not found", true);
        }
    }

    pub fn prompt_for(&mut self, command: &str, label: &str, value: &str) {
        if matches!(command, "search" | "filter") {
            self.search_restore = Some((self.source.clone(), self.filter.clone()));
            if command == "search" {
                self.source = builtins()[1].clone();
            }
        }
        self.prompt = Some(Prompt {
            command: command.into(),
            label: label.into(),
            editor: Editor::from(value.into()),
            history: self.history.len(),
            ..Default::default()
        });
        self.suggest();
    }
    pub fn suggest(&mut self) {
        let Some(mut p) = self.prompt.take() else {
            return;
        };
        let q = p.editor.value.to_lowercase();
        p.index = 0;
        p.items = match p.command.as_str() {
            "command" | "palette" => {
                let mut values: BTreeSet<_> = keys::BINDINGS
                    .iter()
                    .map(|(_, v)| v.to_string())
                    .chain(keys::EXTRA.iter().map(|s| s.to_string()))
                    .collect();
                if let Some(aliases) = self
                    .options
                    .config
                    .pointer("/commands/aliases")
                    .and_then(|v| v.as_object())
                {
                    values.extend(aliases.keys().cloned());
                }
                values
                    .into_iter()
                    .filter(|s| s.contains(&q))
                    .map(|s| {
                        if let Some(reason) = disabled(&s, self) {
                            format!("{s}   · {reason}")
                        } else {
                            s
                        }
                    })
                    .collect()
            }
            "links" | "images" => self
                .detail
                .doc
                .links
                .iter()
                .enumerate()
                .filter_map(|(i, l)| {
                    let n = i + 1;
                    ((p.command == "links" || l.image)
                        && (q.is_empty()
                            || n.to_string() == q
                            || l.url.to_lowercase().contains(&q)))
                    .then(|| format!("{n}  {}", l.url))
                })
                .collect(),
            "search" | "filter" => {
                let token = p.editor.value[..p.editor.pos]
                    .split_whitespace()
                    .next_back()
                    .unwrap_or("");
                perch_core::completions(token)
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            }
            "feed_folder" | "feed_move" => self
                .tree
                .iter()
                .filter(|s| s.query.starts_with("folder:"))
                .map(|s| {
                    let mut path = s.path.clone();
                    path.push(s.title.clone());
                    path.join("/")
                })
                .filter(|path| path.to_lowercase().contains(&q))
                .collect(),
            "feed_auth" => self
                .options
                .config
                .get("auth")
                .and_then(|v| v.as_object())
                .map(|v| {
                    v.keys()
                        .filter(|s| s.to_lowercase().contains(&q))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            "tag_add" | "tag_remove" | "tag_filter" | "tag_edit" => {
                let tags: BTreeSet<_> = self
                    .page
                    .rows
                    .iter()
                    .flat_map(|r| r.tags.iter())
                    .filter(|s| s.to_lowercase().contains(&q))
                    .cloned()
                    .collect();
                tags.into_iter().collect()
            }
            _ => vec![],
        };
        self.prompt = Some(p);
    }
    pub fn submit(&mut self) {
        let Some(p) = self.prompt.take() else { return };
        self.search_at = None;
        let value = p.editor.value.trim();
        let picked = p.items.get(p.index).map(String::as_str).unwrap_or("");
        match p.command.as_str() {
            "palette" | "command" => {
                let name = if p.command == "palette" || value.is_empty() {
                    picked.split_whitespace().next().unwrap_or("")
                } else {
                    value
                };
                self.invoke(name);
            }
            "search" | "filter" => {
                if !value.is_empty() && self.history.last().is_none_or(|v| v != value) {
                    self.history.push(value.into());
                    self.trim_history();
                }
                self.last_query = value.into();
                self.search_restore = None;
                self.filter = value.into();
                self.rebuild();
                self.view.focus = Focus::Articles;
            }
            "find" => {
                self.detail.find = value.into();
                if !value.is_empty() {
                    self.find_in_document(0, false);
                }
            }
            #[cfg(feature = "inline-images")]
            "image_save" if !value.is_empty() && self.image.is_some() => {
                self.action_on("image_save", vec![], value)
            }
            "links" | "images" => {
                if let Some((_, url)) = picked.split_once("  ") {
                    if p.command == "images" {
                        self.action_on(
                            "image",
                            self.detail
                                .value
                                .as_ref()
                                .map_or_else(Vec::new, |a| vec![a.row.id]),
                            url,
                        );
                    } else {
                        self.action_on("open_url", vec![], url);
                    }
                }
            }
            "tag_filter" => {
                self.filter = format!(
                    "tag:{}",
                    quoted(if value.is_empty() { picked } else { value })
                );
                self.rebuild();
            }
            "tag_edit" => {
                let new: BTreeSet<_> = value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                if let Some(r) = self.current() {
                    let old: BTreeSet<_> = r.tags.iter().cloned().collect();
                    let id = r.id;
                    let changes: Vec<_> = old
                        .difference(&new)
                        .map(|name| serde_json::json!({"name":name,"add":false}))
                        .chain(
                            new.difference(&old)
                                .map(|name| serde_json::json!({"name":name,"add":true})),
                        )
                        .collect();
                    if !changes.is_empty() {
                        self.action_on(
                            "tag_patch",
                            vec![id],
                            &serde_json::Value::Array(changes).to_string(),
                        );
                    }
                }
            }
            "tag_add" | "tag_remove" => {
                let tag = if value.is_empty() { picked } else { value };
                if !tag.is_empty() {
                    self.action(&p.command, tag);
                }
            }
            "feed_add" if !value.is_empty() => {
                self.prompt_for("feed_folder", "Folder path · Enter for root", "");
                if let Some(next) = &mut self.prompt {
                    next.payload = serde_json::json!({"url":value});
                }
            }
            "feed_folder" => {
                self.prompt_for(
                    "feed_auth",
                    "Authentication profile ID · Enter for none",
                    "",
                );
                if let Some(next) = &mut self.prompt {
                    next.payload = p.payload;
                    if !value.is_empty() {
                        next.payload["folder"] = value.into();
                    }
                }
            }
            "feed_auth" => {
                let mut data = p.payload;
                if !value.is_empty() {
                    data["auth"] = value.into();
                }
                let folder = data["folder"].as_str().unwrap_or("root").to_owned();
                let auth = data["auth"].as_str().unwrap_or("none").to_owned();
                if self
                    .options
                    .config
                    .pointer("/general/offline")
                    .and_then(|v| v.as_bool())
                    == Some(true)
                {
                    data["offline"] = true.into();
                }
                self.ask(
                    "feed_add",
                    &data.to_string(),
                    format!("Add feed? Folder: {folder} · Auth: {auth} · [y/N]"),
                );
            }
            "import" => self.action("import_preview", value),
            "rule_apply" => self.action("rule_test", value),
            "config_set" if !value.is_empty() => self.ask(
                "config_set",
                value,
                "Save setting?  y Save · n Discard · Esc Cancel",
            ),
            _ if !value.is_empty() || matches!(p.command.as_str(), "rule_test" | "feed_move") => {
                self.action(&p.command, value)
            }
            _ => {}
        }
    }
    fn show_tags(&mut self) {
        let selected = if self.selected_count() == 0 {
            self.ids()
        } else {
            let in_page: Vec<_> = self
                .page
                .rows
                .iter()
                .enumerate()
                .filter(|(i, _)| self.is_selected(*i))
                .map(|(_, r)| r.id)
                .collect();
            if self.selected_count() > in_page.len() {
                if let Some(snapshot) = self.page.snapshot {
                    self.request_bulk(
                        snapshot,
                        self.selection_descriptor(),
                        "tag_stats",
                        "",
                        BulkPhase::Preview,
                    );
                }
                return;
            }
            in_page
        };
        let mut tags = BTreeSet::new();
        for r in &self.page.rows {
            tags.extend(r.tags.iter().cloned());
        }
        if tags.is_empty() {
            self.prompt_for("tag_add", "New tag", "");
            return;
        }
        let lines = tags
            .iter()
            .map(|tag| {
                let count = self
                    .page
                    .rows
                    .iter()
                    .filter(|r| selected.contains(&r.id) && r.tags.contains(tag))
                    .count();
                let mark = if count == 0 {
                    " "
                } else if count == selected.len() {
                    "✓"
                } else {
                    "-"
                };
                format!("[{mark}] {tag}")
            })
            .collect::<Vec<_>>();
        self.panel = Some(Panel {
            kind: "tag_select".into(),
            title: "Edit tags · Space Toggle · Enter Apply · a Add".into(),
            value: lines.join("\n"),
            scroll: 0,
            target: None,
            lines,
            index: 0,
        });
    }
    pub fn back(&mut self, cancel: bool) {
        #[cfg(feature = "inline-images")]
        if self.prompt.is_none() && self.image.take().is_some() {
            self.image_bytes = None;
            self.image_url = None;
            self.redraw = true;
            return;
        }
        if self.confirm.take().is_some() {
            return;
        }
        if self.prompt.take().is_some() {
            self.search_at = None;
            if let Some((source, filter)) = self.search_restore.take() {
                self.source = source;
                self.filter = filter;
                self.rebuild();
            }
            return;
        }
        if self.panel.take().is_some() {
            return;
        }
        if !self.prefix.is_empty() {
            self.prefix.clear();
            self.show_prefix = false;
            return;
        }
        if self.cancel_bulk() {
            return;
        }
        if self.detail.reader {
            self.pending_feed_switch = None;
            if self.read_next || self.seek.is_some_and(|s| s.reader) {
                self.cancel_list();
            }
            self.clear_deferred_browse();
            self.detail.reader = false;
            if self.detail.spotlight.take().is_some() {
                self.selected();
            }
            return;
        }
        if self.anchor.is_some() || self.selected_count() > 0 {
            self.clear_selection();
            return;
        }
        if self.pending_feed_switch.take().is_some() {
            self.toast("Unread feed switch cancelled", false);
            return;
        }
        if self.stop_prefix(true) {
            return;
        }
        if cancel {
            if self.busy.is_some() || self.updating {
                self.cancel_list();
                self.preview_serial += 1;
                self.action("update", "cancel");
                self.toast("Cancellation requested", false);
            } else {
                self.quit = true;
            }
        }
    }

    pub fn show_context_menu(&mut self) {
        let items: &[(&str, &str)] = if self.detail.reader || self.view.focus == Focus::Preview {
            &[
                ("links", "Links"),
                ("images", "Images"),
                ("copy_selection_text", "Copy selected text"),
                ("find", "Find in article"),
                ("open", "Open in browser"),
            ]
        } else if self.view.focus == Focus::Feeds {
            &[
                ("feed_info", "Subscription information"),
                ("feed_edit", "Rename subscription"),
                ("feed_settings", "Subscription settings"),
                ("update_current", "Update subscription"),
                ("feed_pause", "Pause or resume"),
                ("feed_pin", "Pin or unpin"),
                ("feed_read", "Mark subscription as read"),
            ]
        } else {
            &[
                ("reader", "Open reader"),
                ("open", "Open in browser"),
                ("toggle_read", "Toggle read"),
                ("star", "Toggle star"),
                ("later", "Read later"),
                ("tag_select", "Edit tags"),
                ("hide", "Hide or unhide"),
                ("copy_url", "Copy article URL"),
            ]
        };
        self.panel = Some(Panel {
            kind: "context_menu".into(),
            title: "Context menu · Enter Choose".into(),
            lines: items.iter().map(|(c, d)| format!("{c} · {d}")).collect(),
            ..Default::default()
        });
    }
    pub fn invoke(&mut self, command: &str) {
        let (name, value) = command.split_once(' ').unwrap_or((command, ""));
        if name == "images" && !cfg!(feature = "inline-images") {
            self.toast("Inline images disabled · l for links", true);
            return;
        }
        if let Some(reason) = disabled(name, self) {
            self.toast(reason, true);
            return;
        }
        match name {
            "move_next" | "move_previous" | "first" | "last" | "half_down" | "half_up"
            | "page_down" | "page_up" => self.movement(name),
            "reader" if self.view.focus == Focus::Feeds => {
                self.scope(self.nav);
                self.view.focus = Focus::Articles;
            }
            "reader" => self.open_reader(),
            "open_next_reader" | "open_previous_reader" => {
                self.article_move(if name == "open_next_reader" { 1 } else { -1 }, true)
            }
            "next_unread" | "previous_unread" | "next_feed" | "previous_feed" | "next_update"
            | "previous_update" => self.next_matching(name),
            "back" => self.back(false),
            "cancel" => self.back(true),
            "quit" if self.detail.reader || self.anchor.is_some() => self.back(false),
            "quit" => self.quit = true,
            "context_menu" => self.show_context_menu(),
            "redraw" => self.redraw = true,
            "mouse" => self.view.mouse = !self.view.mouse,
            "code_left" => self.detail.x = self.detail.x.saturating_sub(4),
            "code_right" => self.detail.x = self.detail.x.saturating_add(4),
            "left" | "right" if self.view.focus == Focus::Feeds => self.branch(name == "right"),
            "left" | "right" | "feeds" | "articles" | "preview" | "next_pane" | "previous_pane" => {
                match name {
                    "feeds" => self.view.focus = Focus::Feeds,
                    "articles" => self.view.focus = Focus::Articles,
                    "preview" => self.view.focus = Focus::Preview,
                    "left" | "previous_pane" => {
                        self.view.focus = match self.view.focus {
                            Focus::Preview => Focus::Articles,
                            Focus::Articles => Focus::Feeds,
                            Focus::Feeds => Focus::Preview,
                        }
                    }
                    _ => {
                        self.view.focus = match self.view.focus {
                            Focus::Feeds => Focus::Articles,
                            Focus::Articles => Focus::Preview,
                            Focus::Preview => Focus::Feeds,
                        }
                    }
                }
                if self.view.focus == Focus::Feeds {
                    self.view.sidebar = true;
                }
                if self.view.focus == Focus::Preview {
                    self.view.preview = true;
                }
            }
            "help" => {
                let context = self.context();
                let lines = self
                    .bindings()
                    .iter()
                    .map(|(k, v)| format!("{k:14} {:32} {context}", v.join(" → ")))
                    .collect();
                self.panel = Some(Panel {
                    title: "Help · Key / Command / Context".into(),
                    kind: "help".into(),
                    lines,
                    ..Default::default()
                });
            }
            "select" => self.toggle_selected(),
            "visual" => {
                if self.anchor.take().is_none() {
                    self.anchor = Some(self.selection_start());
                    self.select_index(self.index);
                }
            }
            "select_all" | "list_read" | "list_unread" | "older_read" => self.start_bulk(name),
            "feed_read" | "all_read" => {
                let value = if name == "feed_read" {
                    let Some(feed) = self.source_feed() else {
                        self.toast("Select a subscription first", true);
                        return;
                    };
                    feed.to_string()
                } else {
                    String::new()
                };
                self.request_bulk(0, Selection::default(), name, &value, BulkPhase::Preview);
            }
            "delete" | "forget" if self.page.snapshot.is_some() && self.selected_count() > 0 => {
                self.action(name, "")
            }
            "feed_remove" | "delete" | "forget" => self.ask(
                name,
                "",
                format!("Confirm {}?  [y/N]", name.replace('_', " ")),
            ),
            "feed_pin" | "feed_pause" => {
                let src = self
                    .page
                    .sources
                    .iter()
                    .find(|s| s.feed == self.source_feed());
                let action = match (name, src) {
                    ("feed_pause", Some(s)) if s.paused => "feed_resume",
                    ("feed_pin", Some(s)) if s.pinned => "feed_unpin",
                    _ => name,
                };
                self.action(action, "");
            }
            "toggle_read" | "star" | "later" | "hide" | "read" | "unread_article"
            | "later_next" | "hide_read_next" | "read_next" | "open" | "open_next" => {
                if let Some(r) = self.current() {
                    let op = match name {
                        "toggle_read" if r.read => "unread",
                        "unread_article" => "unread",
                        "toggle_read" | "read_next" => "read",
                        "star" if r.starred => "unstar",
                        "later" if r.read_later => "unlater",
                        "hide" if r.hidden => "unhide",
                        "later_next" => "later",
                        "hide_read_next" => "hide_read",
                        "open_next" => "open",
                        _ => name,
                    };
                    if op == "open" && self.options.read_only {
                        if let Some(a) = &self.detail.value {
                            self.action("open_url", &a.url.clone());
                        }
                    } else if op == "open" {
                        self.action_on("open", vec![r.id], "");
                    } else {
                        self.action(op, "");
                    }
                    if name.ends_with("_next") {
                        self.article_move(1, false);
                    }
                }
            }
            "copy_title" => {
                if let Some(title) = self.current().map(|r| r.title.clone()) {
                    self.action("copy", &title);
                }
            }
            "copy_body" => self.action("copy", &self.detail.doc.text()),
            "copy_selection_text" => {
                if let Some((a, b)) = self.detail.selection {
                    self.action(
                        "copy",
                        &self.detail.layout.copy_range(
                            &self.detail.doc,
                            a.min(b),
                            a.max(b),
                            self.detail.x,
                        ),
                    );
                }
            }
            "copy_url"
            | "copy_markdown"
            | "copy_feed"
            | "copy_selection"
            | "copy_selection_markdown" => {
                let what = if name == "copy_feed" {
                    "feed"
                } else if name.ends_with("markdown") {
                    "markdown"
                } else {
                    "url"
                };
                if let Some(snapshot) = self.page.snapshot
                    && name.contains("selection")
                    && self.selected_count() > 0
                {
                    self.request_bulk(
                        snapshot,
                        self.selection_descriptor(),
                        "copy_articles",
                        what,
                        BulkPhase::Preview,
                    );
                    return;
                }
                let ids = if name.contains("selection") {
                    self.ids()
                } else {
                    self.current().map_or_else(Vec::new, |r| vec![r.id])
                };
                self.action_on("copy_articles", ids, what);
            }
            "tag_select" => self.show_tags(),
            "tag_edit" => {
                if let Some(tags) = self.current().map(|r| r.tags.join(", ")) {
                    self.prompt_for("tag_edit", "Tags (comma-separated)", &tags);
                }
            }
            "tag_new" => self.prompt_for("tag_add", "New tag", ""),
            "tag_add" | "tag_remove" | "tag_filter" | "feed_add" | "feed_edit" | "feed_move"
            | "feed_set" | "feed_search" | "folder_add" | "folder_rename" | "config_set"
            | "import" | "rule_test" | "rule_apply" | "command" | "palette" | "filter"
            | "search" | "links" | "images" | "find" => {
                let label = match name {
                    "feed_add" => "Feed or site URL",
                    "feed_move" => "Folder path",
                    "feed_edit" => "Feed name",
                    "feed_set" => "Feed setting (key=JSON or key=inherit)",
                    "folder_rename" => "old → new (use ->)",
                    "config_set" => "Setting (path=value)",
                    "import" => "OPML path",
                    "rule_apply" | "rule_test" => "Rule ID (empty: all)",
                    "links" => "Links · # or search · y Copy",
                    "images" => "Fetch image · # or search",
                    "filter" => "Filter",
                    "search" => "Search",
                    "find" => "Find text",
                    "command" => "Command",
                    "palette" => "Command palette",
                    _ => name,
                };
                if name == "feed_add" && !value.is_empty() {
                    self.action("feed_add", value);
                    return;
                }
                let initial = if name == "filter" {
                    self.filter.clone()
                } else {
                    value.to_string()
                };
                self.prompt_for(name, label, &initial);
                if !value.is_empty() && name != "command" {
                    self.submit();
                }
            }
            "unread" | "all" | "starred" | "read_later" | "updated" | "hidden" | "archived" => {
                let i = match name {
                    "unread" => 0,
                    "all" => 1,
                    "starred" => 2,
                    "read_later" => 3,
                    "updated" => 4,
                    "hidden" => 5,
                    _ => 6,
                };
                self.scope(i);
                self.view.focus = Focus::Articles;
            }
            "reload_list" if self.options.recovery.is_some() || self.options.privacy_held => {
                self.action_on("reload", vec![], "")
            }
            "reload_list" => self.rebuild(),
            "sidebar" => {
                self.view.sidebar = !self.view.sidebar;
                if !self.view.sidebar && self.view.focus == Focus::Feeds {
                    self.view.focus = Focus::Articles;
                }
            }
            "preview_toggle" => {
                self.view.preview = !self.view.preview;
                if !self.view.preview && self.view.focus == Focus::Preview {
                    self.view.focus = Focus::Articles;
                }
            }
            "maximize" => self.view.maximized = !self.view.maximized,
            "layout" => {
                self.view.mode = match self.view.mode {
                    Mode::Horizontal => Mode::Stacked,
                    Mode::Stacked => Mode::Two,
                    Mode::Two => Mode::Single,
                    Mode::Single => Mode::Horizontal,
                }
            }
            "density" => self.view.density = self.view.density % 3 + 1,
            "hide_empty" => {
                self.view.show_empty = !self.view.show_empty;
                self.rebuild_tree();
            }
            "status" => self.view.status = !self.view.status,
            "hints" => self.view.guide = !self.view.guide,
            "reset_width" => {
                self.view.fixed_side = None;
                self.view.fixed_right = None;
                self.view.side = 20;
                self.view.right = 40;
                self.view.bottom = 50;
            }
            "wider" | "narrower" => {
                let delta = if name == "wider" { 5 } else { -5 };
                if self.view.focus == Focus::Feeds {
                    if let Some(side) = &mut self.view.fixed_side {
                        *side = side.saturating_add_signed(delta).max(22);
                        return;
                    }
                    self.view.side = self.view.side.saturating_add_signed(delta).clamp(5, 60);
                } else {
                    let delta = if self.view.focus == Focus::Preview {
                        delta
                    } else {
                        -delta
                    };
                    if let Some(right) = &mut self.view.fixed_right {
                        *right = right.saturating_add_signed(delta).max(40);
                        return;
                    }
                    self.view.right = self.view.right.saturating_add_signed(delta).clamp(10, 80);
                }
            }
            "reverse" => {
                self.descending = !self.descending;
                self.rebuild();
            }
            "sort_fetched" | "sort_published" | "sort_updated" | "sort_title" | "sort_feed"
            | "sort_score" => {
                self.sort = name[5..].into();
                self.rebuild();
            }
            "update_current" | "update_all" | "update_due" | "update_force" | "update_retry"
            | "update_cancel" => self.action("update", &name[7..]),
            "theme" => self.view.look.cycle(),
            "undo" | "redo" => self.action_on(name, vec![], ""),
            "settings" | "diagnostics" | "notifications" | "details" | "feed_info"
            | "feed_settings" | "feed_apply_move" | "backups" | "backup_create" | "rules"
            | "reload" | "tags" | "confirm" | "reset" | "backup_restore" => {
                self.action(name, value)
            }
            _ => {
                let aliases = self
                    .options
                    .config
                    .pointer("/commands/aliases")
                    .and_then(|v| v.get(name));
                let actions = match aliases {
                    Some(serde_json::Value::Array(values)) => {
                        values.iter().filter_map(keys::command).collect::<Vec<_>>()
                    }
                    Some(v) => keys::command(v).into_iter().collect(),
                    None => vec![],
                };
                // Only direct, built-in targets are executable. Prevent cycles
                // even if a malformed alias reaches the UI after validation.
                if !actions.is_empty()
                    && actions.iter().all(|a| {
                        let target = a.split_whitespace().next().unwrap_or("");
                        keys::BINDINGS
                            .iter()
                            .chain(keys::READER)
                            .any(|(_, v)| target == *v)
                            || keys::EXTRA.contains(&target)
                    })
                {
                    for action in actions {
                        self.invoke(&action);
                        if self.confirm.is_some() || self.prompt.is_some() {
                            break;
                        }
                    }
                } else {
                    self.toast("Unknown command · Ctrl+P for choices", true);
                }
            }
        }
    }
}
