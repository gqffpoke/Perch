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
        "feed_remove"
            | "feed_edit"
            | "feed_set"
            | "feed_pause"
            | "feed_resume"
            | "feed_pin"
            | "feed_unpin"
            | "feed_move"
            | "feed_apply_move"
            | "folder_rename"
            | "folder_remove"
    ) {
        if ui.view.focus != Focus::Feeds || ui.detail.reader {
            return Some("Focus Feeds");
        }
        let source = ui.tree.get(ui.nav);
        let folder = source.is_some_and(|s| s.query.starts_with("folder:"));
        if matches!(name, "folder_rename" | "folder_remove") && !folder {
            return Some("Select a folder");
        }
        if source.is_none_or(|s| s.feed.is_none())
            && !(folder && matches!(name, "feed_remove" | "folder_rename" | "folder_remove"))
        {
            return Some("Select a subscription");
        }
    }
    let article = matches!(
        name,
        "toggle_read"
            | "read"
            | "unread_article"
            | "star"
            | "later"
            | "hide"
            | "delete"
            | "forget"
            | "confirm"
            | "reset"
            | "tag_add"
            | "tag_remove"
            | "tag_select"
            | "tag_edit"
            | "tag_new"
            | "read_next"
            | "later_next"
            | "hide_read_next"
            | "open"
            | "open_next"
            | "details"
            | "select"
            | "visual"
            | "copy_title"
            | "copy_body"
            | "copy_markdown"
            | "copy_url"
            | "copy_selection"
            | "copy_selection_markdown"
            | "older_read"
    );
    if article && ui.view.focus == Focus::Feeds && !ui.detail.reader {
        return Some("Focus Articles or Preview");
    }
    if (article || matches!(name, "open_next_reader" | "open_previous_reader"))
        && ui.current().is_none()
    {
        return Some("No article selected");
    }
    if matches!(
        name,
        "links" | "images" | "find" | "code_left" | "code_right" | "copy_selection_text"
    ) && !ui.detail.reader
        && ui.view.focus != Focus::Preview
    {
        return Some("Focus Preview or Reader");
    }
    if name == "images" && !cfg!(feature = "inline-images") {
        return Some("Inline images disabled · l for links");
    }
    if matches!(
        name,
        "feed_info" | "feed_settings" | "feed_read" | "copy_feed" | "update_current"
    ) && ui.source_feed().is_none()
    {
        return Some("Select a subscription first");
    }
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
                | "feed_pin"
                | "feed_unpin"
                | "feed_pause"
                | "feed_resume"
                | "feed_move"
                | "feed_remove"
                | "feed_edit"
                | "feed_apply_move"
                | "feed_set"
                | "folder_rename"
                | "folder_remove"
                | "confirm"
                | "reset"
                | "tag_edit"
                | "tag_add"
                | "tag_remove"
                | "tag_new"
                | "tag_select"
                | "read_next"
                | "later_next"
                | "hide_read_next"
                | "feed_read"
                | "list_read"
                | "list_unread"
                | "older_read"
                | "all_read"
                | "unread_article"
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
    } else if name == "reader" && ui.current().is_none() && ui.view.focus != Focus::Feeds {
        Some("No article selected")
    } else {
        None
    }
}

fn condition(name: &str) -> &'static str {
    match name {
        "folder_rename" | "folder_remove" => "Feeds (folder)",
        "feed_remove" => "Feeds (subscription or folder)",
        "feed_edit" | "feed_set" | "feed_pause" | "feed_resume" | "feed_pin" | "feed_unpin"
        | "feed_move" | "feed_apply_move" => "Feeds (subscription)",
        "feed_info" | "feed_settings" | "feed_read" | "copy_feed" | "update_current" => {
            "Subscription selected"
        }
        "links" | "images" | "find" | "code_left" | "code_right" | "copy_selection_text" => {
            "Preview or Reader"
        }
        "open_next_reader" | "open_previous_reader" => "Reader",
        "toggle_read"
        | "read"
        | "unread_article"
        | "star"
        | "later"
        | "hide"
        | "delete"
        | "forget"
        | "confirm"
        | "reset"
        | "tag_add"
        | "tag_remove"
        | "tag_select"
        | "tag_edit"
        | "tag_new"
        | "read_next"
        | "later_next"
        | "hide_read_next"
        | "open"
        | "open_next"
        | "details"
        | "select"
        | "visual"
        | "copy_title"
        | "copy_body"
        | "copy_markdown"
        | "copy_url"
        | "copy_selection"
        | "copy_selection_markdown"
        | "older_read" => "Articles, Preview, or Reader",
        "select_all" | "list_read" | "list_unread" | "all_read" | "rule_apply" => "Complete list",
        _ => "Global",
    }
}

fn description(name: &str) -> &'static str {
    match name {
        "left" => "Focus left pane or collapse folder",
        "right" => "Focus right pane or expand folder",
        "move_next" => "Move down to the next item or line",
        "move_previous" => "Move up to the previous item or line",
        "first" => "Jump to the first item or top",
        "last" => "Jump to the last item or bottom",
        "half_down" => "Scroll down half a page",
        "half_up" => "Scroll up half a page",
        "page_down" => "Scroll down a full page",
        "page_up" => "Scroll up a full page",
        "next_pane" => "Cycle focus to the next pane",
        "previous_pane" => "Cycle focus to the previous pane",
        "feeds" => "Focus the Feeds pane",
        "articles" => "Focus the Articles pane",
        "preview" => "Focus the Preview pane",
        "help" => "Show keyboard shortcuts and conditions",
        "command" => "Run a command by exact name or alias",
        "palette" => "Search and run commands by name or alias",
        "filter" => "Narrow the current article list",
        "search" => "Find articles across all subscriptions",
        "settings" => "Inspect active configuration values",
        "undo" => "Undo the last article state change",
        "redo" => "Redo the previously undone change",
        "redraw" => "Redraw the terminal screen",
        "back" => "Close overlay, exit reader, or clear selection",
        "quit" => "Exit the application",
        "cancel" => "Cancel active work or exit when idle",
        "reader" => "Read the selected article or open the selected feed",
        "open" => "Open the selected article in the browser",
        "open_next" => "Open in the browser and move to the next article",
        "open_next_reader" => "Open the next article in Reader",
        "open_previous_reader" => "Open the previous article in Reader",
        "toggle_read" => "Switch between read and unread",
        "read" => "Mark the selected article as read",
        "unread_article" => "Mark the selected article as unread",
        "read_next" => "Mark read and move to the next article",
        "star" => "Toggle a favorite bookmark",
        "later" => "Toggle the reading queue",
        "later_next" => "Add to read later and move to the next article",
        "hide" => "Change article visibility",
        "hide_read_next" => "Hide, mark read, and move to the next article",
        "details" => "Show article metadata and sources",
        "confirm" => "Acknowledge an updated article revision",
        "reset" => "Reset manual overrides on the article",
        "next_unread" => "Jump to the next unread article",
        "previous_unread" => "Jump to the previous unread article",
        "next_feed" => "Switch to the next subscription with unread items",
        "previous_feed" => "Switch to the previous subscription with unread items",
        "next_update" => "Jump to the next unconfirmed update",
        "previous_update" => "Jump to the previous unconfirmed update",
        "select" => "Toggle selection on the current article",
        "visual" => "Start or end range selection",
        "select_all" => "Select every article in the current list",
        "list_read" => "Clear unread items in the current results",
        "list_unread" => "Mark all articles in the current results as unread",
        "older_read" => "Mark strictly older articles in the list as read",
        "feed_read" => "Clear unread items in this subscription",
        "all_read" => "Mark all unread articles across subscriptions as read",
        "unread" => "Switch to the All Unread view",
        "all" => "Switch to the All Articles view",
        "starred" => "Switch to the Starred view",
        "read_later" => "Switch to the Read Later view",
        "updated" => "Switch to the Updated view",
        "hidden" => "Switch to the Hidden view",
        "archived" => "Switch to the Archived view",
        "notifications" => "View recent notification history",
        "diagnostics" => "Inspect feed health and profile diagnostics",
        "rules" => "List configured automation rules",
        "rule_test" => "Preview matching articles for rules",
        "rule_apply" => "Preview and apply configured rules",
        "feed_add" => "Subscribe to an RSS or Atom feed by URL",
        "feed_edit" => "Change the subscription display name",
        "feed_remove" => "Unsubscribe feed or delete folder",
        "folder_remove" => "Delete folder and move contents to parent",
        "folder_rename" => "Rename or relocate a folder path",
        "feed_pause" => "Pause or resume automatic updates",
        "feed_move" => "Choose or create a folder path",
        "feed_info" => "Show subscription details and fetch history",
        "feed_settings" => "Inspect per-feed settings and overrides",
        "feed_set" => "Edit a per-feed setting override",
        "feed_apply_move" => "Apply a verified permanent redirect URL",
        "feed_search" => "Locate a subscription by name",
        "feed_pin" => "Pin or unpin a subscription in the tree",
        "update_current" => "Fetch new items for this subscription",
        "update_all" => "Fetch new items for all active subscriptions",
        "update_due" => "Fetch subscriptions that are due for refresh",
        "update_force" => "Force fetch ignoring interval schedule",
        "update_retry" => "Retry subscriptions whose last fetch failed",
        "update_cancel" => "Cancel an in-progress feed refresh",
        "reload_list" => "Refresh the displayed article list",
        "reload" => "Reload configuration files from disk",
        "sort_fetched" => "Sort articles by first fetched time",
        "sort_published" => "Sort articles by publication time",
        "sort_updated" => "Sort articles by last updated time",
        "sort_score" => "Sort articles by rule score",
        "sort_title" => "Sort articles alphabetically by title",
        "sort_feed" => "Sort articles alphabetically by feed name",
        "reverse" => "Reverse the current sort order",
        "sidebar" => "Show or hide the Feeds sidebar",
        "preview_toggle" => "Show or hide the Preview pane",
        "maximize" => "Toggle single-pane focus mode",
        "layout" => "Cycle pane layout modes",
        "density" => "Cycle article row density",
        "hide_empty" => "Toggle hiding subscriptions with no unread items",
        "status" => "Show or hide the status bar",
        "hints" => "Show or hide footer key hints",
        "reset_width" => "Reset pane widths to defaults",
        "wider" => "Widen the focused pane",
        "narrower" => "Narrow the focused pane",
        "copy_url" => "Copy the selected article URL",
        "copy_title" => "Copy the selected article title",
        "copy_markdown" => "Copy the article as a Markdown link",
        "copy_body" => "Copy the full article body as Markdown text",
        "copy_feed" => "Copy the subscription feed URL",
        "copy_selection" => "Copy URLs of all selected articles",
        "copy_selection_markdown" => "Copy Markdown links for selected articles",
        "copy_selection_text" => "Copy highlighted body text to the clipboard",
        "tag_select" => "Open the interactive tag picker",
        "tag_add" => "Add a tag to the selected articles",
        "tag_remove" => "Remove a tag from the selected articles",
        "tag_edit" => "Edit the comma-separated tag list",
        "tag_new" => "Create and attach a new tag",
        "tag_filter" => "Filter the current list by tag",
        "tags" => "Show tags and counts on selected articles",
        "context_menu" => "Open the context menu for the focused pane",
        "mouse" => "Toggle terminal mouse capture",
        "backups" => "List available profile backups",
        "backup_create" => "Create an online backup snapshot",
        "backup_restore" => "Show instructions to restore a backup",
        "import" => "Preview and import subscriptions from OPML",
        "delete" => "Delete selected articles from the reader",
        "forget" => "Permanently delete articles and block re-import",
        "find" => "Search within the article body",
        "links" => "Choose or copy a hyperlink in the body",
        "images" => "Fetch and display an article image",
        "code_left" => "Scroll wide code blocks or tables left",
        "code_right" => "Scroll wide code blocks or tables right",
        "config_set" => "Change and save a configuration value",
        "theme" => "Cycle built-in color themes",
        _ => "",
    }
}

fn term_rank(field: &str, t: &str) -> Option<usize> {
    if field.is_empty() {
        return None;
    }
    if field == t {
        return Some(0);
    }
    if field.starts_with(t) {
        return Some(1);
    }
    let words = || {
        field
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
    };
    if words().any(|w| w.starts_with(t)) {
        return Some(2);
    }
    if field.contains(t) {
        return Some(3);
    }
    let mut chars = field.chars();
    if t.chars().all(|c| chars.any(|x| x == c)) {
        return Some(4);
    }
    let n = t.chars().count();
    let limit = match n {
        0..=3 => return None,
        4..=7 => 1,
        _ => 2,
    };
    words()
        .chain(std::iter::once(field))
        .any(|w| w.chars().count().abs_diff(n) <= limit && strsim::osa_distance(w, t) <= limit)
        .then_some(5)
}

pub(super) fn rank_fields(fields: &[&str], q: &str) -> Option<usize> {
    q.split('|')
        .filter(|g| !g.trim().is_empty())
        .filter_map(|g| {
            g.split_whitespace()
                .map(|t| fields.iter().filter_map(|f| term_rank(f, t)).min())
                .sum::<Option<usize>>()
        })
        .min()
        .or_else(|| {
            q.trim_matches(|c: char| c == '|' || c.is_whitespace())
                .is_empty()
                .then_some(0)
        })
}
impl Ui {
    fn known_builtin(target: &str) -> bool {
        keys::BINDINGS
            .iter()
            .chain(keys::READER)
            .any(|(_, v)| target == *v)
            || keys::EXTRA.contains(&target)
    }

    fn expand_alias(&self, name: &str) -> Option<Vec<String>> {
        let aliases = self
            .options
            .config
            .pointer("/commands/aliases")
            .and_then(|v| v.as_object())?;
        fn walk(
            name: &str,
            aliases: &serde_json::Map<String, serde_json::Value>,
            seen: &mut BTreeSet<String>,
            out: &mut Vec<String>,
        ) -> bool {
            let Some(raw) = aliases.get(name) else {
                return false;
            };
            if seen.len() >= 16 || !seen.insert(name.to_owned()) {
                return false;
            }
            let commands: Vec<_> = match raw {
                serde_json::Value::Array(values) => {
                    values.iter().filter_map(keys::command).collect()
                }
                v => keys::command(v).into_iter().collect(),
            };
            if commands.is_empty() {
                seen.remove(name);
                return false;
            }
            let mut ok = true;
            for cmd in commands {
                let (head, rest) = cmd.split_once(' ').unwrap_or((cmd.as_str(), ""));
                if Ui::known_builtin(head) {
                    out.push(cmd);
                } else if rest.is_empty() && aliases.contains_key(head) {
                    if !walk(head, aliases, seen, out) {
                        ok = false;
                        break;
                    }
                } else {
                    ok = false;
                    break;
                }
            }
            seen.remove(name);
            ok
        }
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        walk(name, aliases, &mut seen, &mut out).then_some(out)
    }

    pub(super) fn blocked(&self, command: &str) -> Option<&'static str> {
        let name = command.split_whitespace().next().unwrap_or("");
        let first = self
            .expand_alias(name)
            .and_then(|list| list.into_iter().next());
        disabled(
            first
                .as_deref()
                .and_then(|s| s.split_whitespace().next())
                .unwrap_or(name),
            self,
        )
    }
    pub(super) fn label<'a>(&self, command: &'a str) -> std::borrow::Cow<'a, str> {
        let (name, args) = command.split_once(' ').unwrap_or((command, ""));
        let row = self.current();
        let src = self.tree.get(self.nav);
        let label = match name {
            "toggle_read" => self.read_label(),
            "star" if row.is_some_and(|r| r.starred) => "Remove star",
            "star" => "Add star",
            "later" if row.is_some_and(|r| r.read_later) => "Remove from read later",
            "later" => "Read later",
            "hide" if row.is_some_and(|r| r.hidden) => "Unhide article",
            "hide" => "Hide article",
            "feed_pin" if src.is_some_and(|s| s.pinned) => "Unpin subscription",
            "feed_pin" => "Pin subscription",
            "feed_pause" if src.is_some_and(|s| s.paused) => "Resume subscription",
            "feed_pause" => "Pause subscription",
            "feed_remove" if src.is_some_and(|s| s.query.starts_with("folder:")) => "Delete folder",
            "feed_remove" => "Unsubscribe",
            "folder_remove" => "Delete folder",
            "folder_rename" => "Rename folder",
            "reader" if self.view.focus == Focus::Feeds => "View feed",
            "reader" => "Open reader",
            "open" => "Open in browser",
            "feed_add" => "Add subscription",
            "feed_edit" => "Rename subscription",
            "feed_move" => "Move subscription",
            "feed_info" => "Subscription information",
            "feed_settings" => "Subscription settings",
            "feed_read" => "Mark subscription as read",
            "list_read" => "Mark list as read",
            "list_unread" => "Mark list as unread",
            "older_read" => "Mark older as read",
            "all_read" => "Mark all as read",
            "filter" => "Filter current list",
            "search" => "Search all feeds",
            "palette" => "Command palette",
            "links" => "Open article link",
            "copy_selection_text" => "Copy selected text",
            "forget" => "Permanently delete article",
            "delete" => "Delete article",
            "find" => "Find in article",
            "config_set" => "Edit setting",
            "tag_select" => "Edit tags",
            "update_current" => "Update subscription",
            "reload_list" => "Reload",
            "reload" => "Reload settings",
            "back" => "Back",
            _ => {
                let mut label = name.replace('_', " ");
                if let Some(c) = label.get_mut(..1) {
                    c.make_ascii_uppercase();
                }
                if !args.is_empty() {
                    label.push(' ');
                    label.push_str(args);
                }
                return label.into();
            }
        };
        if args.is_empty() {
            label.into()
        } else {
            format!("{label} {args}").into()
        }
    }
    pub(super) fn representative(&self, cmd: &str) -> Option<&str> {
        let pane = match self.view.focus {
            Focus::Feeds => "feeds",
            Focus::Articles => "articles",
            Focus::Preview => "preview",
        };
        self.bindings()
            .iter()
            .filter(|(_, v)| v.len() == 1 && v[0] == cmd)
            .min_by_key(|(k, _)| {
                let custom = ["global", "normal", pane, self.context()]
                    .iter()
                    .any(|ctx| {
                        self.options
                            .keymap
                            .get(*ctx)
                            .is_some_and(|map| map.get(k.as_str()).is_some())
                    });
                (!custom, k.chars().count())
            })
            .map(|(k, _)| k.as_str())
    }
    pub(super) fn read_label(&self) -> &'static str {
        if self.current().is_some_and(|r| r.read) {
            "Mark unread"
        } else {
            "Mark read"
        }
    }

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
        self.detail.pressed_link = None;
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
            self.detail.layout.current = Some(n);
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
        p.explicit = false;
        p.items = match p.command.as_str() {
            "command" | "palette" => {
                let mut values: BTreeSet<_> = keys::BINDINGS
                    .iter()
                    .chain(keys::READER)
                    .map(|(_, v)| v.to_string())
                    .chain(keys::EXTRA.iter().map(|s| s.to_string()))
                    .collect();
                let mut labels = std::collections::BTreeMap::<String, Vec<String>>::new();
                if let Some(aliases) = self
                    .options
                    .config
                    .pointer("/commands/aliases")
                    .and_then(|v| v.as_object())
                {
                    for (alias, v) in aliases {
                        let commands: Vec<_> = match v.as_array() {
                            Some(list) => list.iter().filter_map(keys::command).collect(),
                            None => keys::command(v).into_iter().collect(),
                        };
                        if commands.len() == 1 && values.contains(&commands[0]) {
                            labels
                                .entry(commands[0].clone())
                                .or_default()
                                .push(alias.clone());
                        } else if !commands.is_empty() {
                            values.insert(alias.clone());
                            labels.insert(alias.clone(), vec![commands.join(" → ")]);
                        }
                    }
                }
                let query = if p.command == "command"
                    && let Some((head, _)) = q.split_once(' ')
                    && (values.iter().any(|v| v.eq_ignore_ascii_case(head))
                        || labels
                            .values()
                            .flatten()
                            .any(|a| a.eq_ignore_ascii_case(head)))
                {
                    head
                } else {
                    q.as_str()
                };
                let mut found = Vec::new();
                for name in values {
                    let lower = name.to_lowercase();
                    let label = self.label(&name).into_owned();
                    let label_lower = label.to_lowercase();
                    let alias_list = labels.get(&name).cloned().unwrap_or_default();
                    let alias_lowers: Vec<_> =
                        alias_list.iter().map(|a| a.to_lowercase()).collect();
                    let aliases = alias_list.join(", ");
                    let description = description(&name);
                    let desc_lower = description.to_lowercase();
                    let exact = !query.is_empty()
                        && (lower == query || alias_lowers.iter().any(|a| a == query));
                    let mut fields: Vec<&str> = vec![&lower, &label_lower, &desc_lower];
                    fields.extend(alias_lowers.iter().map(String::as_str));
                    let Some(score) = rank_fields(&fields, query) else {
                        continue;
                    };
                    let reason = self.blocked(&name);
                    let mut item = name;
                    if !aliases.is_empty() {
                        item += &format!("   · {aliases}");
                    }
                    if !label.is_empty() {
                        item += &format!("   · {label}");
                    }
                    if !description.is_empty() {
                        item += &format!("   · {description}");
                    }
                    if let Some(r) = reason {
                        item += &format!("   · [{r}]");
                    }
                    found.push((!exact, reason.is_some(), score, item));
                }
                found.sort();
                found.into_iter().map(|(_, _, _, item)| item).collect()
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
            "feed_folder" | "feed_move" => {
                let mut paths = Vec::new();
                for source in self
                    .page
                    .sources
                    .iter()
                    .chain(&self.tree)
                    .filter(|s| s.query.starts_with("folder:"))
                {
                    let mut path = source.path.clone();
                    path.push(source.title.clone());
                    let path = path.join("/");
                    let lower = path.to_lowercase();
                    let score = if lower == q {
                        0
                    } else if lower.starts_with(&q) {
                        1
                    } else if lower.split('/').any(|part| part.starts_with(&q)) {
                        2
                    } else if lower.contains(&q) {
                        3
                    } else {
                        let mut chars = lower.chars();
                        if !q.chars().all(|c| chars.any(|x| x == c)) {
                            continue;
                        }
                        4
                    };
                    paths.push((score, lower, path));
                }
                paths.sort();
                paths.dedup();
                paths.into_iter().map(|(_, _, p)| p).collect()
            }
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
    pub(super) fn place_subscription(&mut self, data: serde_json::Value) {
        self.prompt_for(
            "feed_folder",
            "Folder path · Enter for root",
            data["folder"].as_str().unwrap_or(""),
        );
        if let Some(p) = &mut self.prompt {
            p.payload = data;
        }
    }
    pub(super) fn subscription_url_prompt(&mut self, mut data: serde_json::Value) {
        data["candidate"] = serde_json::Value::Null;
        data["expected_candidate"] = serde_json::Value::Null;
        self.prompt_for(
            "feed_add",
            "Feed URL · Tab Auth",
            data["url"].as_str().unwrap_or(""),
        );
        if let Some(p) = &mut self.prompt {
            p.payload = data;
        }
    }
    pub(super) fn retry_subscription(&mut self, data: serde_json::Value) {
        self.prompt_for(
            "feed_auth",
            "Authentication profile ID · Enter for none",
            data["auth"].as_str().unwrap_or(""),
        );
        if let Some(p) = &mut self.prompt {
            p.payload = data;
        }
    }
    pub fn submit(&mut self) {
        let Some(p) = self.prompt.take() else { return };
        self.search_at = None;
        let value = p.editor.value.trim();
        let picked = p.items.get(p.index).map(String::as_str).unwrap_or("");
        let value = if matches!(p.command.as_str(), "feed_folder" | "feed_move") {
            (if p.explicit { picked } else { value }).trim_end_matches('/')
        } else {
            value
        };
        match p.command.as_str() {
            "palette" | "command" => {
                if p.command == "palette" || p.explicit {
                    if let Some(name) = picked.split_whitespace().next() {
                        self.invoke(name);
                    } else {
                        self.prompt = Some(p);
                    }
                } else {
                    let (name, args) = value.split_once(' ').unwrap_or((value, ""));
                    let args = args.trim_start();
                    let exact = keys::BINDINGS
                        .iter()
                        .chain(keys::READER)
                        .map(|(_, n)| *n)
                        .chain(keys::EXTRA.iter().copied())
                        .chain(
                            self.options
                                .config
                                .pointer("/commands/aliases")
                                .and_then(|a| a.as_object())
                                .into_iter()
                                .flat_map(|a| a.keys().map(String::as_str)),
                        )
                        .find(|n| n.eq_ignore_ascii_case(name));
                    if let Some(cmd) = exact {
                        self.invoke(format!("{cmd} {args}").trim_end());
                    } else {
                        self.prompt = Some(p);
                    }
                }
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
                let mut data = if p.payload["url"] == value {
                    p.payload
                } else {
                    serde_json::json!({"url":value})
                };
                data["candidate"] = serde_json::Value::Null;
                data["expected_candidate"] = serde_json::Value::Null;
                self.action("feed_discover", &data.to_string());
            }
            "feed_auth" => {
                let mut data = p.payload;
                let value = if p.explicit { picked } else { value };
                data["auth"] = if value.is_empty() {
                    serde_json::Value::Null
                } else {
                    value.into()
                };
                self.action("feed_discover", &data.to_string());
            }
            "feed_folder" => {
                let mut data = p.payload;
                data["folder"] = value.into();
                if self
                    .options
                    .config
                    .pointer("/general/offline")
                    .and_then(|v| v.as_bool())
                    == Some(true)
                {
                    data["offline"] = true.into();
                }
                self.action("feed_add", &data.to_string());
            }
            "import" => self.action("import_preview", value),
            "rule_apply" => self.action("rule_test", value),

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
            lines,
            ..Default::default()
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
                self.request_quit();
            }
        }
    }

    fn request_quit(&mut self) {
        if self
            .options
            .config
            .pointer("/ui/confirm_quit")
            .and_then(|v| v.as_bool())
            == Some(false)
        {
            self.quit = true;
            return;
        }
        let label = if self.updating {
            "Quit Perch? Refresh in progress. [y/N]"
        } else {
            "Quit Perch? [y/N]"
        };
        self.ask("quit", "", label);
    }

    pub fn show_context_menu(&mut self) {
        let items: &[&str] = if self.detail.reader || self.view.focus == Focus::Preview {
            &["links", "images", "copy_selection_text", "find", "open"]
        } else if self.view.focus == Focus::Feeds {
            &[
                "feed_info",
                "feed_edit",
                "feed_move",
                "feed_settings",
                "update_current",
                "feed_pause",
                "feed_pin",
                "feed_read",
                "folder_rename",
                "feed_remove",
            ]
        } else {
            &[
                "reader",
                "open",
                "toggle_read",
                "star",
                "later",
                "tag_select",
                "hide",
                "copy_url",
            ]
        };
        let lines: Vec<_> = items
            .iter()
            .filter(|c| disabled(c, self).is_none())
            .map(|c| format!("{c} · {}", self.label(c)))
            .collect();
        if lines.is_empty() {
            self.toast("No actions available", false);
            return;
        }
        self.panel = Some(Panel {
            kind: "context_menu".into(),
            title: "Context menu · Enter Choose".into(),
            lines,
            ..Default::default()
        });
    }
    pub fn invoke(&mut self, command: &str) -> bool {
        let (name, value) = command.split_once(' ').unwrap_or((command, ""));
        if name == "images" && !cfg!(feature = "inline-images") {
            self.toast("Inline images disabled · l for links", true);
            return false;
        }
        if let Some(reason) = self.blocked(name) {
            self.toast(reason, true);
            return false;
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
            "quit" => self.request_quit(),
            "context_menu" => self.show_context_menu(),
            "redraw" => self.redraw = true,
            "mouse" => self.view.mouse = !self.view.mouse,
            "code_left" => {
                self.detail.pressed_link = None;
                self.detail.x = self.detail.x.saturating_sub(4);
            }
            "code_right" => {
                self.detail.pressed_link = None;
                self.detail.x = self.detail.x.saturating_add(4);
            }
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
                let mut lines: Vec<String> = self
                    .bindings()
                    .iter()
                    .map(|(k, v)| {
                        let first = v.first().map(String::as_str).unwrap_or("");
                        let cond = condition(first.split_whitespace().next().unwrap_or(""));
                        let status = v
                            .first()
                            .and_then(|c| self.blocked(c))
                            .map(|r| format!("{cond} ({r})"))
                            .unwrap_or_else(|| cond.to_owned());
                        format!(
                            "{k:14} {:32} {status} · {}",
                            v.join(" → "),
                            v.iter()
                                .map(|c| self.label(c))
                                .collect::<Vec<_>>()
                                .join("; ")
                        )
                    })
                    .collect();
                if !self.detail.reader {
                    let reader_map = self.key_tables.table(self.view.focus as usize, 2);
                    let normal_map = self.bindings();
                    for (k, v) in reader_map {
                        if normal_map.get(k) != Some(v) {
                            let first = v.first().map(String::as_str).unwrap_or("");
                            let cond = condition(first.split_whitespace().next().unwrap_or(""));
                            lines.push(format!(
                                "{k:14} {:32} Reader · {cond} · {}",
                                v.join(" → "),
                                v.iter()
                                    .map(|c| self.label(c))
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            ));
                        }
                    }
                }
                self.panel = Some(Panel {
                    title: "Help · Key / Command / Condition".into(),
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
                        return false;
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
            "feed_remove" | "folder_remove" => {
                let Some(source) = self.tree.get(self.nav) else {
                    return false;
                };
                if name == "feed_remove" && source.feed.is_some() {
                    self.ask(
                        name,
                        "",
                        format!("Unsubscribe from {}? [y/N]", source.title),
                    );
                } else if source.query.starts_with("folder:") {
                    let mut path = source.path.clone();
                    path.push(source.title.clone());
                    let label = format!(
                        "Delete {}? Move {} feeds and {} subfolders to parent [y/N]",
                        path.join("/"),
                        source.folder_counts.0,
                        source.folder_counts.1
                    );
                    self.ask("folder_remove", &path.join("/"), label);
                } else {
                    return false;
                }
            }
            "delete" | "forget" => {
                let count = self.ids().len();
                let verb = if name == "forget" {
                    "Permanently delete"
                } else {
                    "Delete"
                };
                self.ask(name, "", format!("{verb} {count} article(s)? [y/N]"));
            }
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
                    return true;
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
            | "feed_set" | "feed_search" | "folder_rename" | "config_set" | "import"
            | "rule_test" | "rule_apply" | "command" | "palette" | "filter" | "search"
            | "links" | "images" | "find" => {
                let label = match name {
                    "feed_add" => "Feed URL · Tab Auth",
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
                        return true;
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
                        return true;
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
                if let Some(actions) = self.expand_alias(name) {
                    return self.invoke_bindings(actions);
                }
                self.toast("Unknown command · Ctrl+P for choices", true);
                return false;
            }
        }
        true
    }
}
