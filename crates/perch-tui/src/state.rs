use std::{
    collections::{BTreeSet, VecDeque},
    time::{Duration, Instant},
};

use crate::{
    document::{Document, Layout, TextPoint, clean},
    keys::Editor,
    render::{Geometry, Look},
    *,
};

pub(super) const PAGE: usize = 150;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum Focus {
    Feeds,
    #[default]
    Articles,
    Preview,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Horizontal,
    Stacked,
    Two,
    Single,
}

#[derive(Default)]
pub(super) struct View {
    pub focus: Focus,
    pub mode: Mode,
    pub maximized: bool,
    pub sidebar: bool,
    pub preview: bool,
    pub status: bool,
    pub guide: bool,
    pub show_empty: bool,
    pub mouse: bool,
    pub density: usize,
    pub fixed_side: Option<u16>,
    pub fixed_right: Option<u16>,
    pub side: u16,
    pub right: u16,
    pub bottom: u16,
    pub geo: Geometry,
    pub top: usize,
    pub nav_top: usize,
    pub look: Look,
}
impl View {
    pub fn configure(&mut self, opt: &Options) {
        let cfg = &opt.config;
        let flag = |path: &str, default| {
            cfg.pointer(path)
                .and_then(|v| v.as_bool())
                .unwrap_or(default)
        };
        let val = |path: &str| cfg.pointer(path).and_then(|v| v.as_str()).unwrap_or("");
        let pct = |p: &str, default| {
            val(p)
                .strip_suffix('%')
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(default)
                .clamp(5, 90)
        };
        self.fixed_side = val("/ui/layout/sidebar_width").parse().ok();
        self.fixed_right = val("/ui/layout/preview_width").parse().ok();
        self.side = pct("/ui/layout/sidebar_width", 20);
        self.right = pct("/ui/layout/preview_width", 40);
        self.bottom = 50;
        self.density = match val("/ui/articles/density") {
            "expanded" => 3,
            "comfortable" => 2,
            _ => 1,
        };
        self.mode = match val("/ui/layout/mode") {
            "stacked" | "vertical" => Mode::Stacked,
            "two" | "double" | "two-pane" => Mode::Two,
            "single" => Mode::Single,
            _ => Mode::Horizontal,
        };
        self.mouse = flag("/ui/mouse/enabled", true);
        self.show_empty = !flag("/ui/sidebar/hide_empty", false);
        self.sidebar = true;
        self.preview = true;
        self.status = flag("/ui/status", true);
        self.guide = flag("/ui/guide", true);
        self.look = Look::new(opt);
    }
    fn reload(&mut self, old: &Options, new: &Options) {
        let configured = |p: &str| old.config.pointer(p) != new.config.pointer(p);
        let current = std::mem::take(self);
        self.configure(new);
        self.focus = current.focus;
        self.maximized = current.maximized;
        self.sidebar = current.sidebar;
        self.preview = current.preview;
        self.top = current.top;
        self.nav_top = current.nav_top;
        self.geo = current.geo;
        self.bottom = current.bottom;
        if !configured("/ui/layout/mode") {
            self.mode = current.mode;
        }
        if !configured("/ui/layout/sidebar_width") {
            self.side = current.side;
            self.fixed_side = current.fixed_side;
        }
        if !configured("/ui/layout/preview_width") {
            self.right = current.right;
            self.fixed_right = current.fixed_right;
        }
        if !configured("/ui/articles/density") {
            self.density = current.density;
        }
        if !configured("/ui/status") {
            self.status = current.status;
        }
        if !configured("/ui/guide") {
            self.guide = current.guide;
        }
        if !configured("/ui/mouse/enabled") {
            self.mouse = current.mouse;
        }
        if !configured("/ui/sidebar/hide_empty") {
            self.show_empty = current.show_empty;
        }
    }
    pub fn step(&self) -> usize {
        (usize::from(self.geo.articles.height.saturating_sub(1)) / self.density.max(1)).max(1)
    }
}
#[derive(Default)]
pub(super) struct Detail {
    pub value: Option<Article>,
    pub doc: Document,
    pub layout: Layout,
    pub top: usize,
    pub x: usize,
    pub reader: bool,
    pub spotlight: Option<i64>,
    pub find: String,
    pub selection: Option<(TextPoint, TextPoint)>,
    pub pressed_url: bool,
    pub pressed_link: Option<(TextPoint, usize)>,
}
#[derive(Debug, Default)]
pub(super) struct Prompt {
    pub candidates: Option<Panel>,
    pub explicit: bool,
    pub command: String,
    pub label: String,
    pub editor: Editor,
    pub index: usize,
    pub items: Vec<String>,
    pub history: usize,
    pub payload: serde_json::Value,
}
#[derive(Debug, Default)]
pub(super) struct Panel {
    pub previous_folders: Vec<Option<String>>,
    pub kind: String,
    pub scroll: usize,
    pub target: Option<Action>,
    pub title: String,
    pub lines: Vec<String>,
    pub index: usize,
    pub value: String,
}
#[derive(Debug, Clone)]
pub(super) struct Action {
    pub name: String,
    pub ids: Vec<i64>,
    pub feed: Option<i64>,
    pub value: String,
}
impl Action {
    pub fn request(&self) -> Request {
        Request::Action {
            name: self.name.clone(),
            ids: self.ids.clone(),
            feed: self.feed,
            value: self.value.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum DeferredBrowse {
    Rank { target: usize, read: bool },
    Match(Seek),
}

pub(super) struct Prefix {
    token: u64,
    /// Own the initial request's cancellation flag independently of short
    /// page fetches. Dropping a prefix must cancel its active build.
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub deferred: Option<DeferredBrowse>,
}
impl Drop for Prefix {
    fn drop(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Seek {
    pub reverse: bool,
    pub updates: bool,
    pub reader: bool,
}
impl Seek {
    pub fn matches(self, row: &Row) -> bool {
        if self.updates {
            row.unconfirmed
        } else {
            !row.read
        }
    }
}

/// App-level selection is independent of the visible page.
pub(super) struct Ui {
    pub dwell: dwell::Dwell,
    pub options: Options,
    pub key_tables: keys::Tables,
    pub view: View,
    pub detail: Detail,
    pub page: Page,
    pub index: usize,
    pub offset: usize,
    pub source: Source,
    pub filter: String,
    pub highlights: perch_core::DisplayMatches,
    pub sort: String,
    pub descending: bool,
    pub tree: Vec<Source>,
    pub feed_width: usize,
    pub reveal_feed: Option<i64>,
    pub collapsed: BTreeSet<Vec<String>>,
    pub nav: usize,
    pub picked: BTreeSet<i64>,
    pub anchor: Option<usize>,
    pub range: Option<(usize, usize)>,
    pub included: BTreeSet<usize>,
    pub excluded: BTreeSet<usize>,
    pub bulk_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub bulk_confirm: Option<(String, Request)>,
    pub panel: Option<Panel>,
    pub prompt: Option<Prompt>,
    pub confirm: Option<(String, Action)>,
    pub history: Vec<String>,
    pub input_epoch: u64,
    pub prefix: String,
    pub prefix_context: &'static str,
    pub prefix_at: Instant,
    // Snapshot the policy so a reload does not change an in-flight shortcut.
    pub prefix_delay: Duration,
    pub prefix_timeout: Duration,
    pub show_prefix: bool,
    pub note: Option<(String, Instant, bool)>,
    pub dirty: bool,
    pub redraw: bool,
    pub quit: bool,
    pub last_click: Option<(u16, u16, Instant)>,
    pub hover: &'static str,
    pub thumb_offset: u16,
    pub pointer_anchor: Option<(i64, usize, Option<u64>)>,
    pub drag: &'static str,
    pub preview_at: Option<Instant>,
    pub restore_offset: usize,
    pub restore_id: Option<i64>,
    pub search_at: Option<Instant>,
    pub scope_at: Option<Instant>,
    pub query_serial: u64,
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub preview_serial: u64,
    pub fetching_list: bool,
    pub replacing_list: bool,
    pub prefix_list: Option<Prefix>,
    pub pending_feed_switch: Option<bool>,
    awaiting_privacy_epoch: Option<u64>,
    pub list_invalidated: bool,
    pub displayed_title: Option<String>,
    pub pending: VecDeque<Job>,
    pub changed: bool,
    pub last_query: String,
    pub read_next: bool,
    pub seek: Option<Seek>,
    pub search_restore: Option<(Source, String)>,
    pub updating: bool,
    pub busy: Option<Instant>,
    pub last_poll: Instant,
    #[cfg(feature = "inline-images")]
    pub image: Option<ratatui_image::protocol::Protocol>,
    #[cfg(feature = "inline-images")]
    pub image_bytes: Option<std::sync::Arc<[u8]>>,
    #[cfg(feature = "inline-images")]
    pub image_url: Option<String>,
}
pub(super) fn builtins() -> Vec<Source> {
    [
        ("All Unread", "is:unread"),
        ("All Articles", ""),
        ("Starred", "is:starred"),
        ("Read Later", "is:read_later"),
        ("Updated", "is:updated"),
        ("Hidden", "is:hidden"),
        ("Archived", "is:archived"),
    ]
    .into_iter()
    .map(|(title, query)| Source {
        title: title.into(),
        query: query.into(),
        ..Default::default()
    })
    .collect()
}

pub(super) fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}
pub(super) fn oldest(row: &Row, sort: &str) -> i64 {
    match sort {
        "published" => row.published.unwrap_or(row.fetched),
        "updated" => row.updated,
        _ => row.fetched,
    }
}
impl Ui {
    pub fn new(options: Options) -> Self {
        let now = Instant::now();
        let tree = builtins();
        let mut view = View::default();
        view.configure(&options);
        let sort = options
            .config
            .pointer("/ui/articles/sort")
            .and_then(|v| v.as_str())
            .unwrap_or("published")
            .to_string();
        let descending = options
            .config
            .pointer("/ui/articles/order")
            .and_then(|v| v.as_str())
            != Some("asc");
        let panel = options
            .recovery
            .as_deref()
            .or(options
                .privacy_held
                .then_some("Privacy settings are awaiting safe application"))
            .map(|error| Panel {
                kind: "recovery".into(),
                title: "Recovery · e Edit   R Reload".into(),
                lines: error.lines().map(clean).collect(),
                ..Default::default()
            });
        let mut ui = Self {
            dwell: Default::default(),
            key_tables: keys::Tables::new(&options),
            options,
            view,
            detail: Detail::default(),
            source: tree[0].clone(),
            page: Page::default(),
            index: 0,
            offset: 0,
            filter: String::new(),
            highlights: Default::default(),
            sort,
            descending,
            tree,
            feed_width: 0,
            reveal_feed: None,
            nav: 0,
            collapsed: BTreeSet::new(),
            picked: BTreeSet::new(),
            anchor: None,
            range: None,
            included: BTreeSet::new(),
            excluded: BTreeSet::new(),
            bulk_cancel: None,
            bulk_confirm: None,
            panel,
            prompt: None,
            confirm: None,
            history: vec![],
            input_epoch: 0,
            prefix: String::new(),
            prefix_context: "",
            prefix_at: now,
            prefix_delay: Duration::ZERO,
            prefix_timeout: Duration::ZERO,
            show_prefix: false,
            note: None,
            dirty: true,
            redraw: false,
            quit: false,
            last_click: None,
            hover: "",
            thumb_offset: 0,
            pointer_anchor: None,
            drag: "",
            preview_at: None,
            restore_offset: 0,
            restore_id: None,
            search_at: None,
            scope_at: None,
            query_serial: 0,
            cancel: Default::default(),
            preview_serial: 0,
            fetching_list: false,
            replacing_list: false,
            prefix_list: None,
            pending_feed_switch: None,
            awaiting_privacy_epoch: None,
            list_invalidated: false,
            displayed_title: None,
            pending: VecDeque::new(),
            changed: false,
            last_query: String::new(),
            read_next: false,
            seek: None,
            search_restore: None,
            updating: false,
            busy: None,
            last_poll: now,
            #[cfg(feature = "inline-images")]
            image: None,
            #[cfg(feature = "inline-images")]
            image_bytes: None,
            #[cfg(feature = "inline-images")]
            image_url: None,
        };
        ui.restore_ui();
        ui
    }
    fn may_remember_ui(&self) -> bool {
        !self.options.read_only
            && !self.options.privacy_held
            && self.options.recovery.is_none()
            && self
                .options
                .config
                .pointer("/general/remember_ui")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
    }
    pub fn search_debounce(&self) -> Duration {
        let n = self
            .options
            .config
            .pointer("/search/debounce")
            .and_then(|v| v.as_str())
            .and_then(|s| s.strip_suffix("ms"))
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(200)
            .clamp(150, 250);
        Duration::from_millis(n)
    }
    pub fn trim_history(&mut self) {
        let limit = self
            .options
            .config
            .pointer("/search/history_limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(100) as usize;
        const HISTORY_BYTES: usize = 8 * 1024 * 1024;
        let mut bytes = 0usize;
        let keep = self
            .history
            .iter()
            .rev()
            .take(limit)
            .take_while(|q| {
                bytes = bytes.saturating_add(q.capacity() + size_of::<String>());
                bytes <= HISTORY_BYTES
            })
            .count();
        self.history.drain(..self.history.len() - keep);
    }
    pub fn restore_ui(&mut self) {
        if !self.may_remember_ui() {
            return;
        }
        let Some(v) = self.options.ui_state.as_ref().filter(|v| v["version"] == 1) else {
            return;
        };
        let value = |k: &str| v.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let flag = |k: &str, d: bool| v.get(k).and_then(|v| v.as_bool()).unwrap_or(d);
        let u16val = |k: &str| {
            v.get(k)
                .and_then(|v| v.as_u64())
                .and_then(|x| u16::try_from(x).ok())
        };
        self.view.focus = match value("focus") {
            "feeds" => Focus::Feeds,
            "preview" => Focus::Preview,
            _ => Focus::Articles,
        };
        self.view.mode = match value("mode") {
            "stacked" => Mode::Stacked,
            "two" => Mode::Two,
            "single" => Mode::Single,
            "horizontal" => Mode::Horizontal,
            _ => self.view.mode,
        };
        self.view.sidebar = flag("sidebar", self.view.sidebar);
        self.view.preview = flag("preview", self.view.preview);
        self.view.status = flag("status", self.view.status);
        self.view.guide = flag("guide", self.view.guide);
        self.view.show_empty = !flag("hide_empty", !self.view.show_empty);
        self.view.density = usize::from(
            u16val("density")
                .filter(|n| (1..=3).contains(n))
                .unwrap_or(self.view.density as u16),
        );
        self.view.side = u16val("side")
            .filter(|n| (5..=90).contains(n))
            .unwrap_or(self.view.side);
        self.view.right = u16val("right")
            .filter(|n| (5..=90).contains(n))
            .unwrap_or(self.view.right);
        self.view.bottom = u16val("bottom")
            .filter(|n| (5..=90).contains(n))
            .unwrap_or(self.view.bottom);
        self.view.fixed_side = u16val("fixed_side").filter(|n| *n > 0);
        self.view.fixed_right = u16val("fixed_right").filter(|n| *n > 0);
        let sort = value("sort");
        if ["fetched", "published", "updated", "score", "title", "feed"].contains(&sort) {
            self.sort = sort.into();
        }
        self.descending = flag("descending", self.descending);
        let feed = v["feed"].as_i64().filter(|&n| n > 0);
        if let Some(id) = feed {
            // Only numeric feed identifiers, never stored search or URL text.
            self.source = Source {
                feed: Some(id),
                title: "Subscription".into(),
                ..Default::default()
            };
        } else if let Some(builtin) = v["scope"].as_u64().and_then(|n| self.tree.get(n as usize)) {
            self.source = builtin.clone();
        }
        self.restore_offset = v["offset"]
            .as_u64()
            .filter(|n| *n <= 100_000_000)
            .map_or(0, |n| n as usize / PAGE * PAGE);
        self.restore_id = v["article_id"].as_i64().filter(|&n| n > 0);
    }
    pub fn initial_list(&mut self) {
        self.list(0, 0, false);
    }
    pub fn save_ui_state(&mut self) {
        if !self.may_remember_ui() {
            return;
        }
        let scope = builtins()
            .iter()
            .position(|s| s.query == self.source.query && s.title == self.source.title);
        let can_restore_loc = !self.list_invalidated
            && self.filter.is_empty()
            && (scope.is_some() || self.source.feed.is_some());
        let focus = match self.view.focus {
            Focus::Feeds => "feeds",
            Focus::Articles => "articles",
            Focus::Preview => "preview",
        };
        let mode = match self.view.mode {
            Mode::Horizontal => "horizontal",
            Mode::Stacked => "stacked",
            Mode::Two => "two",
            Mode::Single => "single",
        };
        let value = serde_json::json!({
            "version":1,"focus":focus,"mode":mode,"sidebar":self.view.sidebar,"preview":self.view.preview,
            "status":self.view.status,"guide":self.view.guide,"hide_empty":!self.view.show_empty,
            "density":self.view.density,"side":self.view.side,"right":self.view.right,"bottom":self.view.bottom,
            "fixed_side":self.view.fixed_side,"fixed_right":self.view.fixed_right,"sort":self.sort,"descending":self.descending,
            "scope":scope,"feed":self.source.feed,"offset":if can_restore_loc{self.offset}else{0},
            "article_id":can_restore_loc.then(||self.current().map(|r|r.id)).flatten()
        });
        // One save per clean shutdown. Never enqueue a configuration mutation.
        self.queue(Job {
            req: Request::Action {
                name: "ui_state_save".into(),
                ids: vec![],
                feed: None,
                value: value.to_string(),
            },
            ..Default::default()
        });
    }

    pub fn current(&self) -> Option<&Row> {
        if self.detail.spotlight.is_some() {
            self.detail.value.as_ref().map(|a| &a.row)
        } else {
            self.page.rows.get(self.index).filter(|r| !r.removed)
        }
    }
    pub fn source_feed(&self) -> Option<i64> {
        if self.view.focus == Focus::Feeds {
            self.tree.get(self.nav).and_then(|s| s.feed)
        } else {
            self.source
                .feed
                .or_else(|| self.current().map(|r| r.feed_id).filter(|&id| id > 0))
        }
    }
    pub fn ids(&self) -> Vec<i64> {
        if self.picked.is_empty() {
            self.current().map_or_else(Vec::new, |r| vec![r.id])
        } else {
            self.picked.iter().copied().collect()
        }
    }
    pub fn toast(&mut self, s: impl AsRef<str>, error: bool) {
        self.note = Some((
            clean(s.as_ref()),
            Instant::now() + Duration::from_secs(if error { 8 } else { 3 }),
            error,
        ));
        self.dirty = true;
    }
    pub fn queue(&mut self, job: Job) {
        // Coalesce disposable reads but never replace a submitted mutation.
        match &job.req {
            Request::Article(_) => self
                .pending
                .retain(|j| !matches!(j.req, Request::Article(_))),
            Request::List { .. } => self
                .pending
                .retain(|j| !matches!(j.req, Request::List { .. })),
            Request::Poll if !self.pending.is_empty() => return,
            _ => {}
        }
        self.pending.push_back(job);
    }
    pub fn browse_building(&self) -> bool {
        self.prefix_list
            .as_ref()
            .is_some_and(|p| p.cancel.is_some())
    }

    pub fn order_unavailable(&self) -> bool {
        self.list_invalidated || self.prefix_list.is_some()
    }

    pub fn bulk_unavailable(&mut self) -> bool {
        if !self.order_unavailable() {
            return false;
        }
        let why = if self.replacing_list || self.browse_building() {
            "Wait for the list to finish before selecting or changing it in bulk"
        } else {
            "List incomplete · R to rebuild before bulk operations"
        };
        self.toast(why, false);
        true
    }

    pub fn defer_browse(&mut self, request: DeferredBrowse) -> bool {
        if let Some(prefix) = self.prefix_list.as_mut()
            && prefix.cancel.is_some()
        {
            prefix.deferred = Some(request);
            self.restore_id = None;
            self.toast(
                "Waiting for the rest of the list · Esc / Ctrl+C to cancel",
                false,
            );
            true
        } else if self.order_unavailable() {
            self.toast("List incomplete · R Retry", false);
            true
        } else {
            false
        }
    }

    pub fn clear_deferred_browse(&mut self) {
        if let Some(prefix) = self.prefix_list.as_mut() {
            prefix.deferred = None;
        }
        self.restore_id = None;
    }

    pub fn poll_interval(&self) -> Duration {
        if self.browse_building()
            || self.pending_feed_switch.is_some()
            || self.awaiting_privacy_epoch.is_some()
        {
            Duration::from_millis(75)
        } else {
            Duration::from_secs(1)
        }
    }

    pub fn stop_prefix(&mut self, explicit: bool) -> bool {
        let Some(p) = self.prefix_list.as_mut() else {
            return false;
        };
        let Some(cancel) = p.cancel.take() else {
            return false;
        };
        let token = p.token;
        cancel.store(true, std::sync::atomic::Ordering::Release);
        p.deferred = None;
        self.page.building = false;
        self.dirty = true;
        if explicit {
            self.pending_feed_switch = None;
            self.queue(Job {
                req: Request::Action {
                    name: "browse_cancel".into(),
                    ids: vec![],
                    feed: None,
                    value: token.to_string(),
                },
                ..Default::default()
            });
            self.toast("List cancelled · R Retry", false);
        }
        true
    }

    fn accept_browse_ready(&mut self, snapshot: u64, total: usize) {
        if self.list_invalidated
            || self.page.snapshot != Some(snapshot)
            || !self
                .prefix_list
                .as_ref()
                .is_some_and(|p| p.token == snapshot && p.cancel.is_some())
        {
            return;
        }
        if total < self.offset.saturating_add(self.page.rows.len()) {
            self.stop_prefix(false);
            self.toast(
                "List count no longer matches the displayed rows · R Retry",
                true,
            );
            return;
        }
        let Some(mut prefix) = self.prefix_list.take() else {
            return;
        };
        // No longer a build: do not signal cancellation on the ready snapshot.
        prefix.cancel.take();
        self.page.building = false;
        self.page.total = Some(total);
        if let Some(nav) = prefix.deferred.take() {
            match nav {
                DeferredBrowse::Rank { target, read } => self.move_article_to(target, read),
                DeferredBrowse::Match(seek) => {
                    self.seek_page(seek, self.offset, self.page.rows.len(), self.page.total)
                }
            }
        }
    }

    pub fn seek_page(&mut self, seek: Seek, offset: usize, count: usize, total: Option<usize>) {
        if !(seek.reverse && offset == 0) && self.defer_browse(DeferredBrowse::Match(seek)) {
            return;
        }
        if seek.reverse && offset == 0
            || !seek.reverse && total.map_or(count < PAGE, |n| n <= offset + count)
        {
            self.toast("No further matching article", false);
            return;
        }
        let next = if seek.reverse {
            offset.saturating_sub(PAGE)
        } else {
            offset + count
        };
        self.list(next, 0, true);
        self.seek = Some(seek);
    }
    pub fn cancel_list(&mut self) {
        self.fetching_list = false;
        self.replacing_list = false;
        self.read_next = false;
        self.seek = None;
        self.cancel
            .store(true, std::sync::atomic::Ordering::Release);
        self.cancel = Default::default();
        self.query_serial = self.query_serial.wrapping_add(1);
        self.pending
            .retain(|j| !matches!(j.req, Request::List { .. }));
    }
    pub fn query(&self) -> String {
        match (self.source.query.is_empty(), self.filter.is_empty()) {
            (true, _) => self.filter.clone(),
            (_, true) => self.source.query.clone(),
            _ => format!("({}) ({})", self.source.query, self.filter),
        }
    }
    pub fn list(&mut self, offset: usize, select: usize, reuse: bool) {
        if self.options.privacy_held {
            return;
        }
        if !reuse {
            self.dwell.cancel();
            self.pending_feed_switch = None;
            self.stop_prefix(false);
            self.list_invalidated = true;
        }
        self.cancel_list();
        self.cancel_bulk();
        self.fetching_list = true;
        self.replacing_list = !reuse;
        let req = Request::List {
            query: self.query(),
            feed: self.source.feed,
            offset,
            limit: PAGE,
            reuse,
            sort: self.sort.clone(),
            descending: self.descending,
            cancel: self.cancel.clone(),
            incremental: self
                .prompt
                .as_ref()
                .is_some_and(|p| matches!(p.command.as_str(), "filter" | "search")),
        };
        self.queue(Job {
            req,
            serial: self.query_serial,
            select,
            highlight_filter: (!reuse && !self.filter.is_empty()).then(|| self.filter.clone()),
            ..Default::default()
        });
        self.dirty = true;
    }
    pub fn rebuild(&mut self) {
        self.feed_width = 0;
        self.restore_id = None;
        self.restore_offset = 0;
        self.clear_selection();
        self.changed = false;
        self.view.top = 0;
        self.list(0, 0, false);
    }
    pub fn scope(&mut self, index: usize) {
        self.reveal_feed = None;
        self.scope_at = None;
        if let Some(src) = self.tree.get(index) {
            self.source = src.clone();
            self.nav = index;
            self.filter.clear();
            self.rebuild();
        }
    }
    pub fn open_notice(&mut self, id: i64) {
        if self.options.privacy_held {
            return;
        }
        self.detail = Detail {
            reader: true,
            spotlight: Some(id),
            ..Default::default()
        };
        self.preview_serial = self.preview_serial.wrapping_add(1);
        self.preview_at = None;
        self.fetch_body(id);
    }
    fn fetch_body(&mut self, id: i64) {
        let highlight = self
            .options
            .config
            .pointer("/reader/code/highlight")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        self.queue(Job {
            req: Request::Article(id),
            serial: self.preview_serial,
            highlight,
            ..Default::default()
        });
    }
    pub fn selected(&mut self) {
        self.preview_serial = self.preview_serial.wrapping_add(1);
        self.detail = Detail {
            reader: self.detail.reader,
            ..Default::default()
        };
        self.preview_at = self.current().map(|_| {
            Instant::now() + Duration::from_millis(if self.detail.reader { 0 } else { 70 })
        });
        self.dirty = true;
    }
    pub fn rebuild_tree(&mut self) {
        // Editing a subscription from an article focuses its feed without
        // changing the article scope. Keep that target across async refreshes.
        let reveal = self.reveal_feed.take();
        let focused_feed = if reveal.is_some() {
            reveal
        } else if self.view.focus == Focus::Feeds {
            self.tree.get(self.nav).and_then(|s| s.feed)
        } else {
            None
        };
        let mut tree = builtins();
        tree[0].unread = self.page.unread;
        tree[1].unread = self.page.unread;
        tree[1].visible = self.page.visible;
        // Merge explicit counts and inferred ancestors before sorting. Pinning
        // a descendant promotes the branch without splitting its siblings.
        let mut groups = std::collections::BTreeMap::<Vec<String>, Vec<Source>>::new();
        let mut folders = std::collections::BTreeMap::<Vec<String>, Source>::new();
        let mut promoted = BTreeSet::new();
        let active_folder: Option<Vec<String>> =
            self.source.query.starts_with("folder:").then(|| {
                let mut path = self.source.path.clone();
                path.push(self.source.title.clone());
                path
            });
        let mut max_width = 0;
        for src in &self.page.sources {
            if reveal.is_some() && src.feed == reveal {
                for depth in 1..=src.path.len() {
                    self.collapsed.remove(&src.path[..depth]);
                }
            }
            if src.feed.is_some()
                && active_folder
                    .as_ref()
                    .is_none_or(|folder| src.path.starts_with(folder.as_slice()))
            {
                max_width = max_width.max(unicode_width::UnicodeWidthStr::width(
                    clean(&src.title).as_str(),
                ));
            }
            if !self.view.show_empty
                && src.unread == 0
                && !src.pinned
                && src.feed.is_some()
                && src.feed != self.source.feed
                && src.feed != focused_feed
            {
                continue;
            }
            let mut path = vec![];
            for name in &src.path {
                let parent = path.clone();
                path.push(name.clone());
                if src.pinned {
                    promoted.insert(path.clone());
                }
                folders.entry(path.clone()).or_insert_with(|| Source {
                    query: format!("folder:{}", quoted(&path.join("/"))),
                    title: name.clone(),
                    path: parent,
                    ..Default::default()
                });
            }
            if src.feed.is_none() && src.query.starts_with("folder:") {
                path.push(src.title.clone());
                folders.insert(path, src.clone());
            } else {
                groups.entry(path).or_default().push(src.clone());
            }
        }
        for (_, folder) in folders {
            groups.entry(folder.path.clone()).or_default().push(folder);
        }
        for siblings in groups.values_mut() {
            siblings.sort_by_cached_key(|s| {
                let mut path = s.path.clone();
                path.push(s.title.clone());
                let folder = s.query.starts_with("folder:");
                (
                    s.pinned || promoted.contains(&path),
                    folder,
                    std::cmp::Reverse(s.title.to_lowercase()),
                )
            });
        }
        let mut todo = groups.remove(&vec![]).unwrap_or_default();
        while let Some(src) = todo.pop() {
            let mut path = src.path.clone();
            path.push(src.title.clone());
            if src.query.starts_with("folder:")
                && !self.collapsed.contains(&path)
                && let Some(children) = groups.remove(&path)
            {
                todo.extend(children);
            }
            tree.push(src);
        }
        let previous = std::mem::replace(&mut self.tree, tree);
        if self.feed_width == 0 {
            self.feed_width = if max_width > 0 {
                max_width
            } else {
                self.page
                    .rows
                    .iter()
                    .map(|r| unicode_width::UnicodeWidthStr::width(clean(&r.feed).as_str()))
                    .max()
                    .unwrap_or(0)
            };
        }
        self.nav = focused_feed
            .and_then(|id| self.tree.iter().position(|s| s.feed == Some(id)))
            .or_else(|| {
                if self.view.focus != Focus::Feeds || reveal.is_some() {
                    return None;
                }
                let old = previous.get(self.nav)?;
                if old.feed.is_none() && !old.query.starts_with("folder:") {
                    return None;
                }
                // A refresh may remove several ancestors at once. Restore the
                // cursor only, without scheduling navigation or a read timer.
                if old.feed.is_none()
                    && let Some(index) = self.tree.iter().position(|s| s.query == old.query)
                {
                    return Some(index);
                }
                for depth in (0..old.path.len()).rev() {
                    if let Some(index) = self.tree.iter().position(|s| {
                        s.query.starts_with("folder:")
                            && s.path == old.path[..depth]
                            && s.title == old.path[depth]
                    }) {
                        return Some(index);
                    }
                }
                Some(
                    self.tree
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| s.feed.is_some() || s.query.starts_with("folder:"))
                        .min_by_key(|(i, _)| i.abs_diff(self.nav))
                        .map_or(0, |(i, _)| i),
                )
            })
            .or_else(|| {
                self.tree
                    .iter()
                    .position(|s| s.feed == self.source.feed && s.query == self.source.query)
            })
            .unwrap_or(0);
    }
    pub fn is_selected(&self, index: usize) -> bool {
        let Some(row) = self.page.rows.get(index) else {
            return false;
        };
        if row.removed {
            return false;
        }
        if self.page.snapshot.is_none() {
            return self.picked.contains(&row.id);
        }
        let rank = self.offset + index;
        !self.excluded.contains(&rank)
            && (self.included.contains(&rank)
                || self.range.is_some_and(|(a, b)| (a..=b).contains(&rank)))
    }
    pub fn selected_count(&self) -> usize {
        if self.page.snapshot.is_none() {
            return self.picked.len();
        }
        self.range
            .map_or(0, |(a, b)| b.saturating_sub(a).saturating_add(1))
            .saturating_add(self.included.len())
            .saturating_sub(self.excluded.len())
    }
    pub fn toggle_selected(&mut self) {
        let Some(id) = self.current().map(|r| r.id) else {
            return;
        };
        if self.page.snapshot.is_none() {
            if !self.picked.insert(id) {
                self.picked.remove(&id);
            }
            return;
        }
        let i = self.offset + self.index;
        // Bound sparse overrides independently of the dataset. Use Visual for
        // large ranges rather than accumulating a separate entry per article.
        if self.range.is_some_and(|(a, b)| (a..=b).contains(&i)) {
            if !self.excluded.remove(&i) {
                if self.excluded.len() < 4096 {
                    self.excluded.insert(i);
                } else {
                    self.toast("Use Visual to adjust large ranges", true);
                }
            }
        } else if !self.included.remove(&i) {
            if self.included.len() < 4096 {
                self.included.insert(i);
            } else {
                self.toast("Use Visual to select large ranges", true);
            }
        }
    }
    pub fn clear_selection(&mut self) {
        self.pointer_anchor = None;
        self.anchor = None;
        self.picked.clear();
        self.range = None;
        self.included.clear();
        self.excluded.clear();
    }
    pub fn update_range(&mut self) {
        if let Some(anchor) = self.anchor {
            if self.page.snapshot.is_some() {
                let pos = self.offset + self.index;
                self.range = Some((anchor.min(pos), anchor.max(pos)));
                self.included.clear();
                self.excluded.clear();
            } else {
                let lo = anchor.min(self.index);
                let hi = anchor.max(self.index);
                self.picked = self
                    .page
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(i, r)| (lo..=hi).contains(i) && !r.removed)
                    .map(|(_, r)| r.id)
                    .collect();
            }
        }
    }
    /// Extend the existing selection without expanding a large snapshot into individual IDs.
    pub fn add_pointer_range(&mut self, base: usize) {
        let end = self.selection_start();
        let (mut lo, mut hi) = (base.min(end), base.max(end));
        if self.page.snapshot.is_none() {
            self.picked.extend(
                self.page.rows[lo..=hi]
                    .iter()
                    .filter(|r| !r.removed)
                    .map(|r| r.id),
            );
            return;
        }
        if let Some((a, b)) = self.range {
            if a > hi.saturating_add(1) || lo > b.saturating_add(1) {
                // The bulk protocol accepts one continuous range plus sparse overrides.
                if hi - lo + self.included.len() < 4096 {
                    self.included.extend(lo..=hi);
                    return;
                }
                if b - a + self.included.len() >= 4096 {
                    self.toast("Selection too large", true);
                    return;
                }
                self.included
                    .extend((a..=b).filter(|i| !self.excluded.contains(i)));
                self.excluded.clear();
            } else {
                self.excluded.retain(|i| !(lo..=hi).contains(i));
                lo = lo.min(a);
                hi = hi.max(b);
            }
        }
        self.included.retain(|i| !(lo..=hi).contains(i));
        self.range = Some((lo, hi));
    }
    pub fn selection_start(&self) -> usize {
        if self.page.snapshot.is_some() {
            self.offset + self.index
        } else {
            self.index
        }
    }
    pub fn selection_descriptor(&self) -> Selection {
        Selection {
            range: self.range,
            include: self.included.iter().copied().collect(),
            exclude: self.excluded.iter().copied().collect(),
            older: None,
        }
    }
    pub fn request_bulk(
        &mut self,
        snapshot: u64,
        selection: Selection,
        operation: &str,
        value: &str,
        phase: BulkPhase,
    ) {
        if self.bulk_unavailable() {
            return;
        }
        if self.options.privacy_held
            || self.options.recovery.is_some()
            || self.options.read_only && !matches!(operation, "copy_articles" | "tag_stats")
        {
            self.toast("Bulk operation is unavailable on this profile", true);
            return;
        }
        if self.bulk_cancel.is_some() {
            self.toast("A bulk operation is running", true);
            return;
        }
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.bulk_cancel = Some(cancel.clone());
        self.queue(Job {
            req: Request::Bulk {
                snapshot,
                selection,
                operation: operation.into(),
                value: value.into(),
                phase,
                cancel,
            },
            serial: self.query_serial,
            ..Default::default()
        });
    }
    pub fn cancel_bulk(&mut self) -> bool {
        if let Some(cancel) = self.bulk_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
            self.pending
                .retain(|j| !matches!(j.req, Request::Bulk { .. }));
            self.toast("Bulk cancellation requested", false);
            true
        } else {
            self.bulk_confirm.take().is_some()
        }
    }
    pub fn confirm_bulk(&mut self, accept: bool) {
        let Some((
            _,
            Request::Bulk {
                snapshot,
                selection,
                operation,
                value,
                phase,
                ..
            },
        )) = self.bulk_confirm.take()
        else {
            return;
        };
        if accept {
            self.request_bulk(snapshot, selection, &operation, &value, phase);
        }
    }
    pub fn start_bulk(&mut self, name: &str) {
        if self.bulk_unavailable() {
            return;
        }
        if self.page.rows.is_empty() {
            self.toast("No articles in this view", true);
            return;
        }
        let older = (name == "older_read")
            .then(|| self.current().map(|r| (r.id, oldest(r, &self.sort))))
            .flatten();
        if name == "older_read" && older.is_none() {
            return;
        }
        if let (Some(snapshot), Some(total)) = (self.page.snapshot, self.page.total) {
            let range = (total > 0).then_some((0, total.saturating_sub(1)));
            if name == "select_all" {
                self.clear_selection();
                self.range = range;
                return;
            }
            let selection = Selection {
                range,
                older,
                ..Default::default()
            };
            self.request_bulk(
                snapshot,
                selection,
                if name == "list_unread" {
                    "unread"
                } else {
                    "read"
                },
                "",
                BulkPhase::Preview,
            );
        } else if name == "select_all" && self.page.total == Some(self.page.rows.len()) {
            self.picked = self
                .page
                .rows
                .iter()
                .filter(|r| !r.removed)
                .map(|r| r.id)
                .collect();
        } else {
            self.toast(
                "Wait for the full list snapshot, or press R to rebuild",
                false,
            );
        }
    }
    pub fn tick(&mut self, now: Instant) {
        self.reconcile_dwell();
        if self
            .note
            .as_ref()
            .is_some_and(|(_, deadline, _)| now >= *deadline)
        {
            self.note = None;
            self.dirty = true;
        }
        if !self.prefix.is_empty() {
            let age = now.duration_since(self.prefix_at);
            if !self.prefix_timeout.is_zero() && age >= self.prefix_timeout {
                self.prefix.clear();
                self.show_prefix = false;
                self.dirty = true;
            } else if age >= self.prefix_delay && !self.show_prefix {
                self.show_prefix = true;
                self.dirty = true;
            }
        }
        if self.scope_at.is_some_and(|at| now >= at) {
            self.scope(self.nav);
        }
        if self.search_at.is_some_and(|at| now >= at) {
            self.search_at = None;
            if let Some(p) = &self.prompt
                && matches!(p.command.as_str(), "search" | "filter")
            {
                let expr = p.editor.value.trim().to_string();
                self.filter = if expr.chars().count() == 1
                    && expr.chars().next().is_some_and(char::is_alphanumeric)
                {
                    self.toast("One character: title only · Enter for full text", false);
                    expr
                } else {
                    expr
                };
                self.rebuild();
            }
        }
        if self.preview_at.is_some_and(|at| now >= at) {
            self.preview_at = None;
            if let Some(row) = self.current() {
                self.fetch_body(row.id);
            }
        }
        if now.duration_since(self.last_poll) >= self.poll_interval() {
            self.last_poll = now;
            if self.busy.is_none() {
                self.queue(Job::default());
            }
        }
    }

    pub fn observe_privacy_epoch(&mut self, epoch: u64) {
        if self.options.privacy_epoch == epoch || self.awaiting_privacy_epoch == Some(epoch) {
            return;
        }
        self.awaiting_privacy_epoch = Some(epoch);
        // The atomic signal may be newer than any completed worker reply.
        // Keep the old Options epoch until a reply attests the current policy.
        self.options.privacy_held = true;
        self.scrub_private_view();
        self.panel = Some(Panel {
            kind: "recovery".into(),
            title: "Recovery · e Edit   R Reload".into(),
            lines: vec!["Waiting to confirm the current privacy settings".into()],
            ..Default::default()
        });
    }

    fn scrub_private_view(&mut self) {
        self.dwell.clear_private_state();
        self.stop_prefix(false);
        self.cancel_list();
        self.cancel_bulk();
        // Never leave a prior privacy generation behind the recovery modal.
        // The backend separately stops old jobs and closes restricted reads.
        self.pending.clear();
        self.page = Page::default();
        self.prefix_list = None;
        self.pending_feed_switch = None;
        self.index = 0;
        self.offset = 0;
        self.nav = 0;
        self.reveal_feed = None;
        self.feed_width = 0;
        self.source = builtins()[0].clone();
        self.displayed_title = None;
        self.list_invalidated = false;
        self.view.top = 0;
        self.view.nav_top = 0;
        self.preview_serial = self.preview_serial.wrapping_add(1);
        self.detail = Detail::default();
        self.filter.clear();
        self.last_query.clear();
        self.history.clear();
        self.collapsed.clear();
        self.drag = "";
        self.last_click = None;
        self.highlights = Default::default();
        self.search_restore = None;
        self.preview_at = None;
        self.search_at = None;
        self.scope_at = None;
        self.restore_offset = 0;
        self.restore_id = None;
        self.clear_selection();
        self.prompt = None;
        self.confirm = None;
        self.prefix.clear();
        self.show_prefix = false;
        self.note = None;
        self.changed = false;
        #[cfg(feature = "inline-images")]
        {
            self.image = None;
            self.image_bytes = None;
            self.image_url = None;
        }
        self.panel = None;
        self.rebuild_tree();
        self.redraw = true;
        self.dirty = true;
    }

    pub fn accept(&mut self, mut done: Done) {
        let continuation = done.job.continuation.take();
        let is_open_url = matches!(
            &done.job.req,
            Request::Action { name, .. } if name == "open_url"
        );
        let success = (matches!(
            done.result,
            Ok(Response::Changed | Response::Message(_) | Response::FeedPlaced(_))
        ) || (is_open_url && matches!(done.result, Ok(Response::Idle))))
            && self.awaiting_privacy_epoch.is_none();
        self.accept_reply(done);
        if success
            && let Some((epoch, commands)) = continuation
            && epoch == self.input_epoch
            && !self.sequence_stopped()
        {
            self.invoke_bindings(commands);
        }

        self.finish_dwell_move();
        self.reconcile_dwell();
    }

    fn accept_reply(&mut self, done: Done) {
        let job = done.job;
        self.busy = None;
        if let Some(epoch) = self.awaiting_privacy_epoch {
            if !matches!(&done.result, Ok(Response::Options(options)) if options.privacy_epoch == epoch)
            {
                return;
            }
            self.awaiting_privacy_epoch = None;
        }
        match &job.req {
            Request::List { .. } if job.serial != self.query_serial => return,
            Request::List { .. } => {
                self.fetching_list = false;
                self.replacing_list = false;
            }
            Request::Article(_) if job.serial != self.preview_serial => return,
            Request::AutoMarkRead { id, cancel, .. } => {
                self.finish_dwell_request(*id, cancel, &done.result);
            }
            Request::Bulk { cancel, phase, .. } => {
                if self
                    .bulk_cancel
                    .as_ref()
                    .is_some_and(|active| std::sync::Arc::ptr_eq(active, cancel))
                {
                    self.bulk_cancel = None;
                }
                if matches!(phase, BulkPhase::Preview)
                    && (cancel.load(std::sync::atomic::Ordering::Acquire)
                        || job.serial != self.query_serial)
                {
                    return;
                }
            }
            _ => {}
        }
        let poll = matches!(job.req, Request::Poll);
        let action = if let Request::Action {
            name, ids, value, ..
        } = &job.req
        {
            Some((name.as_str(), ids, value.as_str()))
        } else {
            None
        };
        let refresh = action.filter(|(name, _, _)| *name == "refresh_rows");
        if let Some((_, _, expected)) = refresh
            && (self.fetching_list
                || job.serial != self.query_serial
                || expected.parse::<u64>().ok() != self.page.snapshot)
        {
            return;
        }
        let response = match done.result {
            Ok(r) => r,
            Err(err) => {
                if let Some((op @ ("feed_discover" | "feed_add"), _, value)) = action
                    && self.prompt.is_none()
                    && self.panel.is_none()
                    && !self.options.privacy_held
                    && let Ok(data) = serde_json::from_str(value)
                {
                    let data: serde_json::Value = data;
                    let auth_error = err.to_lowercase().contains("auth") || err.contains("401");
                    let choices_changed = err.contains("Feed choices changed")
                        || err.contains("Discover feeds again");
                    if op == "feed_add" && !auth_error && !choices_changed {
                        self.place_subscription(data);
                    } else if auth_error {
                        self.retry_subscription(data);
                    } else {
                        self.subscription_url_prompt(data);
                    }
                }
                self.toast(err, true);
                if matches!(job.req, Request::List { .. }) {
                    self.read_next = false;
                    self.pending_feed_switch = None;
                }
                return;
            }
        };
        if matches!(response, Response::Idle) && poll {
            return;
        }
        if self.options.privacy_held
            && (matches!(
                response,
                Response::List(_)
                    | Response::AutoRead(_)
                    | Response::Article(_)
                    | Response::Image(_)
                    | Response::BulkPreview { .. }
            ) || matches!(response, Response::Panel { .. } | Response::FeedChoices(_))
                && !action.is_some_and(|(name, _, _)| matches!(name, "settings" | "diagnostics")))
        {
            return;
        }
        if refresh.is_some() {
            if let Response::List(p) = response
                && p.snapshot == self.page.snapshot
            {
                self.merge(p);
            }
            return;
        }
        self.dirty = true;
        if let Some((name, ids, value)) = action
            && !matches!(response, Response::Panel { .. } | Response::FeedChoices(_))
        {
            if name == "feed_add"
                && let Response::FeedPlaced(id) = &response
            {
                self.source = Source {
                    feed: Some(*id),
                    title: "Subscription".into(),
                    ..Default::default()
                };
                self.filter.clear();
                self.search_restore = None;
                self.page.rows.clear();
                self.page.snapshot = None;
                self.page.total = None;
                self.displayed_title = None;
                self.index = 0;
                self.offset = 0;
                self.preview_serial = self.preview_serial.wrapping_add(1);
                self.preview_at = None;
                self.detail = Detail::default();
            }
            self.reflect(name, ids, value);
            // A subsequent quick return to a manually unread article needs its
            // authoritative epoch; never infer it from an optimistic UI delta.
            if name == "unread"
                && self.page.snapshot.is_some()
                && !self.quit
                && !self.fetching_list
                && !self.list_invalidated
            {
                self.refresh_visible_rows(Some(ids));
            }
        }
        match response {
            Response::BulkPreview {
                token,
                count,
                undoable,
                summary,
            } => {
                let Request::Bulk {
                    snapshot,
                    selection,
                    operation,
                    value,
                    phase: BulkPhase::Preview,
                    ..
                } = job.req
                else {
                    return;
                };
                if count == 0 {
                    self.toast("No articles would change", false);
                } else {
                    let undo = if undoable { "" } else { "Cannot undo · " };
                    self.bulk_confirm = Some((
                        format!("{undo}{}: {count} articles [y/N]", clean(&summary)),
                        Request::Bulk {
                            snapshot,
                            selection,
                            operation,
                            value,
                            phase: BulkPhase::Commit {
                                token,
                                allow_no_undo: !undoable,
                            },
                            cancel: Default::default(),
                        },
                    ));
                }
            }
            Response::BrowseReady { snapshot, total } if poll => {
                self.accept_browse_ready(snapshot, total)
            }
            Response::BrowseFailed { snapshot, error } if poll => {
                if self.page.snapshot == Some(snapshot) && self.stop_prefix(false) {
                    self.toast(format!("{error} · R Retry"), true);
                }
            }
            Response::BrowseReady { .. } | Response::BrowseFailed { .. } => {}
            Response::List(mut p) if matches!(job.req, Request::List { .. }) => {
                let mut select = job.select;
                let mut resume_offset = None;
                if let Request::List {
                    offset,
                    reuse,
                    ref cancel,
                    ..
                } = job.req
                {
                    if reuse && self.page.snapshot.is_some() && self.page.snapshot != p.snapshot {
                        self.toast("List changed · R Retry", true);
                        return;
                    }
                    if p.building {
                        let Some(token) = p.snapshot else {
                            self.pending_feed_switch = None;
                            self.toast("Invalid list prefix · R Retry", true);
                            return;
                        };
                        p.total = None;
                        if reuse {
                            // An unavailable page cannot establish a total or
                            // erase the previous prefix.
                            if p.rows.is_empty() || !self.browse_building() {
                                return;
                            }
                        } else {
                            self.prefix_list = Some(Prefix {
                                token,
                                cancel: Some(cancel.clone()),
                                deferred: None,
                            });
                            if std::sync::Arc::ptr_eq(&self.cancel, cancel) {
                                self.cancel = Default::default();
                            }
                        }
                    } else if !reuse {
                        self.prefix_list = None;
                    }
                    if let Some(seek) = self.seek.take() {
                        let target = if seek.reverse {
                            p.rows.iter().rposition(|r| seek.matches(r))
                        } else {
                            p.rows.iter().position(|r| seek.matches(r))
                        };
                        if let Some(idx) = target {
                            select = idx;
                            self.read_next = seek.reader;
                        } else {
                            self.seek_page(seek, offset, p.rows.len(), p.total);
                            return;
                        }
                    }
                    // End/next-page requests on a not-yet-counted snapshot may
                    // discover an exact page boundary. Keep the last real page.
                    if offset > 0 && p.rows.is_empty() && !self.page.rows.is_empty() {
                        self.page.total = p.total.or(Some(offset));
                        self.read_next = false;
                        if job.select == usize::MAX {
                            self.select_index(self.page.rows.len().saturating_sub(1));
                        }
                        return;
                    }
                    if job.select == usize::MAX && p.total.is_none() && p.rows.len() == PAGE {
                        self.page = p;
                        self.offset = offset;
                        self.index = PAGE - 1;
                        self.selected();
                        self.list(offset + PAGE, usize::MAX, true);
                        return;
                    }
                    if self.source.feed.is_some_and(|fid| {
                        self.source.title == "Subscription"
                            && !p.sources.iter().any(|s| s.feed == Some(fid))
                    }) {
                        self.source = builtins()[0].clone();
                        self.rebuild();
                        return;
                    }
                    if offset > 0 && p.rows.is_empty() && self.page.rows.is_empty() {
                        self.restore_offset = 0;
                        self.restore_id = None;
                        self.list(0, 0, true);
                        return;
                    }
                    if let Some(fid) = self.source.feed
                        && self.source.title == "Subscription"
                        && let Some(src) = p.sources.iter().find(|s| s.feed == Some(fid))
                    {
                        self.source = src.clone();
                    }
                    if !reuse && offset == 0 && self.restore_offset > 0 {
                        resume_offset = Some(std::mem::take(&mut self.restore_offset));
                    } else if let Some(id) = self.restore_id.take() {
                        select = p
                            .rows
                            .iter()
                            .position(|r| r.id == id && !r.removed)
                            .unwrap_or(select);
                    }
                    self.offset = offset;
                    self.list_invalidated = false;
                    self.displayed_title = Some(if self.filter.is_empty() {
                        self.source.title.clone()
                    } else {
                        format!("{} · {}", self.source.title, self.filter)
                    });
                }
                if self.page.snapshot.is_some() && self.page.snapshot != p.snapshot {
                    self.clear_selection();
                }
                if let Some(terms) = done.match_terms {
                    self.highlights = terms;
                }
                self.page = p;
                self.index = select.min(self.page.rows.len().saturating_sub(1));
                self.update_range();
                self.view.top = 0;
                self.rebuild_tree();
                if !self.page.unread_counts_pending
                    && let Some(reverse) = self.pending_feed_switch.take()
                {
                    self.move_unread_feed(reverse);
                    if self.replacing_list {
                        return;
                    }
                }
                self.selected();
                if let Some(target) = resume_offset {
                    if let Some(prefix) = self.prefix_list.as_mut()
                        && prefix.cancel.is_some()
                    {
                        // A previous session's deeper rank must not hold up
                        // publication of the current first visible prefix.
                        prefix.deferred = Some(DeferredBrowse::Rank {
                            target,
                            read: false,
                        });
                    } else {
                        self.move_article_to(target, false);
                    }
                }
                if self.read_next {
                    self.read_next = false;
                    self.open_reader();
                }
            }
            Response::List(_) => {}
            Response::Article(a)
                if self.detail.spotlight == Some(a.row.id)
                    || self.current().is_some_and(|r| r.id == a.row.id) =>
            {
                if self.detail.spotlight == Some(a.row.id)
                    && (!a.row.read || a.row.unconfirmed)
                    && !self.options.read_only
                    && self.options.recovery.is_none()
                {
                    self.action_on("view", vec![a.row.id], "");
                }
                self.detail.pressed_link = None;
                self.detail.layout = Default::default();
                self.detail.selection = None;
                self.detail.doc = done.doc.unwrap_or_default();
                self.detail.value = Some(a);
            }
            Response::Article(_) => {}
            Response::Message(s) => self.toast(s, false),
            Response::FeedPlaced(id) => {
                self.feed_width = 0;
                self.reveal_feed = Some(id);
                self.view.focus = Focus::Feeds;
                self.scope_at = None;
                self.dwell.cancel();
                self.toast("Subscription saved", false);
            }
            Response::FeedChoices(items) => {
                if self.panel.is_some() || self.prompt.is_some() || self.confirm.is_some() {
                    return;
                }
                if let Some(("feed_discover", _, value)) = action {
                    let (lines, previous_folders) = items
                        .into_iter()
                        .map(|(url, folder)| (clean(&url), folder))
                        .unzip();
                    self.panel = Some(Panel {
                        title: "Available feeds".into(),
                        kind: "feed_discover".into(),
                        lines,
                        previous_folders,
                        value: value.into(),
                        ..Default::default()
                    });
                }
            }
            Response::Panel { title, lines } => {
                if matches!(&job.req, Request::Bulk { operation,.. } if operation=="tag_stats") {
                    self.panel = Some(Panel {
                        kind: "tag_select".into(),
                        title: "Edit tags · Space Toggle · Enter Apply · a Add".into(),
                        value: lines.join("\n"),
                        lines,
                        ..Default::default()
                    });
                    return;
                }
                let (kind, value) = action.map_or(("panel", ""), |(name, _, value)| (name, value));
                let kind = if matches!(kind, "feed_discover" | "feed_add")
                    && title == "Already subscribed"
                {
                    "feed_search"
                } else {
                    kind
                };
                if kind == "feed_discover" {
                    if self.panel.is_some() || self.prompt.is_some() || self.confirm.is_some() {
                        return;
                    }
                    if title == "Restore subscription" || lines.len() <= 1 {
                        if let Ok(mut data) = serde_json::from_str::<serde_json::Value>(value) {
                            if title == "Restore subscription" {
                                if let Some(folder) = lines.first() {
                                    data["folder"] = folder.clone().into();
                                }
                                if let Some(candidate) = lines.get(1) {
                                    data["candidate"] = 1.into();
                                    data["expected_candidate"] = candidate.clone().into();
                                }
                            } else if !lines.is_empty() {
                                data["candidate"] = 1.into();
                                data["expected_candidate"] = lines[0].clone().into();
                            }
                            self.place_subscription(data);
                        }
                        return;
                    }
                }
                self.panel = Some(Panel {
                    target: if let Request::Action {
                        name,
                        ids,
                        feed,
                        value,
                    } = &job.req
                    {
                        Some(Action {
                            name: name.clone(),
                            ids: ids.clone(),
                            feed: *feed,
                            value: value.clone(),
                        })
                    } else {
                        None
                    },
                    scroll: 0,
                    kind: kind.into(),
                    previous_folders: Vec::new(),
                    title: clean(&title),
                    lines: lines.iter().map(|l| clean(l)).collect(),
                    value: value.into(),
                    index: 0,
                });
            }
            Response::Options(opts) => {
                if self.options.config != opts.config {
                    self.feed_width = 0;
                }
                let was_recovering = self.options.recovery.is_some() || self.options.privacy_held;
                let was_privacy_held = self.options.privacy_held;
                let new_privacy_epoch = self.options.privacy_epoch != opts.privacy_epoch;
                let recovery_changed = self.options.recovery != opts.recovery;
                if self.panel.as_ref().is_some_and(|p| p.kind == "recovery")
                    && opts.recovery.is_none()
                    && !opts.privacy_held
                {
                    self.panel = None;
                }

                let changed = |p: &str| self.options.config.pointer(p) != opts.config.pointer(p);
                let sort_changed = changed("/ui/articles/sort");
                let order_changed = changed("/ui/articles/order");
                let code_changed = changed("/reader/code/highlight");
                let debounce_changed = changed("/search/debounce");
                if sort_changed {
                    self.sort = opts
                        .config
                        .pointer("/ui/articles/sort")
                        .and_then(|v| v.as_str())
                        .unwrap_or("published")
                        .into();
                }
                if order_changed {
                    self.descending = opts
                        .config
                        .pointer("/ui/articles/order")
                        .and_then(|v| v.as_str())
                        != Some("asc");
                }
                self.view.reload(&self.options, &opts);
                self.dwell.reload(&self.options, &opts, Instant::now());
                if self.options.keymap != opts.keymap {
                    self.key_tables = keys::Tables::new(&opts);
                }
                self.options = opts;
                if new_privacy_epoch
                    || self.options.privacy_held && (!was_privacy_held || recovery_changed)
                {
                    self.scrub_private_view();
                    if let Some(message) = self.options.recovery.as_deref().or(self
                        .options
                        .privacy_held
                        .then_some("Privacy settings are awaiting safe application"))
                    {
                        self.panel = Some(Panel {
                            kind: "recovery".into(),
                            title: "Recovery · e Edit   R Reload".into(),
                            lines: message.lines().map(clean).collect(),
                            ..Default::default()
                        });
                    }
                }
                if self.options.privacy_held {
                    return;
                }
                self.trim_history();
                self.rebuild_tree();
                if sort_changed || order_changed || was_recovering || new_privacy_epoch {
                    self.rebuild();
                }
                if code_changed {
                    if let Some(id) = self.detail.spotlight {
                        self.open_notice(id);
                    } else {
                        self.selected();
                    }
                }
                if debounce_changed && self.search_at.is_some() {
                    self.search_at = Some(Instant::now() + self.search_debounce());
                }
                self.toast("Settings reloaded", false);
                self.redraw = true;
            }
            Response::AutoRead(page) => {
                if self.query_serial == job.serial && !self.quit && !self.list_invalidated {
                    self.changed = true;
                    if let Some(page) = page
                        && page.snapshot.is_some()
                        && page.snapshot == self.page.snapshot
                    {
                        if let Some(article) = self.detail.value.as_mut()
                            && let Some(row) = page.rows.iter().find(|row| row.id == article.row.id)
                        {
                            article.row.clone_from(row);
                        }
                        self.merge(page);
                    }
                }
            }
            Response::Changed
                if poll
                    || matches!(
                        job.req,
                        Request::Bulk {
                            phase: BulkPhase::Commit { .. },
                            ..
                        }
                    ) =>
            {
                self.changed = true;
                // A poll can complete after a newer list is queued while
                // the screen still contains the older list's IDs.
                if self.fetching_list || self.list_invalidated {
                    return;
                }
                if self.page.rows.is_empty() && self.page.snapshot.is_none() {
                    self.rebuild();
                } else {
                    self.refresh_visible_rows(None);
                }
            }
            Response::Changed => {
                if action.is_some_and(|(name, _, _)| {
                    name.starts_with("feed_") || name.starts_with("folder_")
                }) {
                    self.feed_width = 0;
                }
                self.toast("Saved", false)
            }
            Response::UpdateRunning(active) => self.updating = active,
            Response::Idle => {}
            Response::Image(_) if job.serial != self.preview_serial => {}
            Response::Image(_bytes) => {
                #[cfg(feature = "inline-images")]
                {
                    self.image_url = action.map(|(_, _, url)| url.to_owned());
                    self.image_bytes = Some(_bytes.into());
                    self.image = done.image;
                }
                #[cfg(not(feature = "inline-images"))]
                self.toast("Inline images are disabled in this build", true);
            }
        }
    }
    fn refresh_visible_rows(&mut self, changed: Option<&[i64]>) {
        // Sparse refreshes are safe only on a frozen snapshot: on live lists
        // merge treats a missing slot as deletion. Poll/bulk always fetch all.
        let ids = match (self.page.snapshot, changed) {
            (Some(_), Some(ids)) => ids.to_vec(),
            _ => self.page.rows.iter().map(|r| r.id).collect(),
        };
        self.queue(Job {
            req: Request::Action {
                name: "refresh_rows".into(),
                ids,
                feed: self.source.feed,
                value: self
                    .page
                    .snapshot
                    .map_or_else(String::new, |token| token.to_string()),
            },
            serial: self.query_serial,
            ..Default::default()
        });
    }
    fn merge(&mut self, p: Page) {
        let before = self.current().map(|r| (r.id, r.updated));
        let mut new: std::collections::HashMap<_, _> =
            p.rows.into_iter().map(|r| (r.id, r)).collect();
        let original = self.page.rows.len();
        self.page.rows.retain_mut(|r| {
            if let Some(fresh) = new.remove(&r.id) {
                *r = fresh;
                true
            } else if self.page.snapshot.is_some() {
                // A frozen slot is removed only by an explicit tombstone.
                // A partial metadata refresh simply leaves the slot alone.
                true
            } else {
                self.picked.remove(&r.id);
                false
            }
        });
        if let Some(total) = self.page.total.as_mut() {
            *total = total.saturating_sub(original - self.page.rows.len());
        }
        self.index = self
            .page
            .rows
            .iter()
            .position(|r| Some(r.id) == before.map(|s| s.0))
            .unwrap_or_else(|| self.index.min(self.page.rows.len().saturating_sub(1)));
        if self.current().map(|r| (r.id, r.updated)) != before {
            self.selected();
        }
        self.page.visible = p.visible;
        self.page.sources = p.sources;
        let badges_finished = self.page.unread_counts_pending && !p.unread_counts_pending;
        self.page.unread_counts_pending = p.unread_counts_pending;
        self.page.unread = p.unread;
        self.page.last_refresh = p.last_refresh;
        self.page.next_refresh = p.next_refresh;
        self.rebuild_tree();
        self.dirty = true;
        if badges_finished && let Some(reverse) = self.pending_feed_switch.take() {
            self.move_unread_feed(reverse);
        }
    }
    fn reflect(&mut self, name: &str, ids: &[i64], value: &str) {
        if matches!(
            name,
            "undo"
                | "redo"
                | "delete"
                | "forget"
                | "feed_add"
                | "feed_edit"
                | "feed_pause"
                | "feed_resume"
                | "feed_pin"
                | "feed_unpin"
                | "feed_move"
                | "feed_set"
                | "feed_apply_move"
                | "folder_rename"
                | "folder_remove"
                | "feed_remove"
                | "import"
                | "rule_apply"
        ) {
            let restore = matches!(
                name,
                "feed_add" | "feed_move" | "feed_remove" | "folder_remove"
            )
            .then(|| self.current().map(|r| r.id))
            .flatten();
            self.rebuild();
            self.restore_id = restore;
            return;
        }
        if !matches!(
            name,
            "read"
                | "view"
                | "open"
                | "unread"
                | "star"
                | "unstar"
                | "later"
                | "unlater"
                | "hide"
                | "hide_read"
                | "unhide"
                | "confirm"
                | "tag_add"
                | "tag_remove"
                | "feed_read"
                | "all_read"
        ) {
            return;
        }
        let feed = self.source_feed();
        let wanted: BTreeSet<i64> = ids.iter().copied().collect();
        for r in &mut self.page.rows {
            if !(wanted.contains(&r.id)
                || name == "all_read"
                || name == "feed_read" && Some(r.feed_id) == feed)
            {
                continue;
            }
            let prev = r.read;
            match name {
                "read" | "all_read" | "feed_read" => r.read = true,
                "view" | "open" => {
                    r.read = true;
                    r.unconfirmed = false;
                }
                "unread" => r.read = false,
                "star" => r.starred = true,
                "unstar" => r.starred = false,
                "later" => r.read_later = true,
                "unlater" => r.read_later = false,
                "hide" => r.hidden = true,
                "unhide" => r.hidden = false,
                "hide_read" => {
                    r.hidden = true;
                    r.read = true;
                }
                "confirm" => r.unconfirmed = false,
                "tag_add" if !r.tags.iter().any(|t| t == value) => r.tags.push(value.to_owned()),
                "tag_remove" => r.tags.retain(|s| s != value),
                _ => {}
            }
            if r.read != prev {
                if r.read {
                    self.page.unread = self.page.unread.saturating_sub(1);
                } else {
                    self.page.unread += 1;
                }
            }
        }
        if let Some(s) = self.tree.first_mut() {
            s.unread = self.page.unread;
        }
    }
}
