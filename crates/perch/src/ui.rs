use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result, bail};
use perch_app::{
    config,
    refresh::{NEVER, Scope},
    wire::Output,
};
use perch_storage::{self as storage, Change, SearchOptions};
use perch_tui::{Article, Options, Page, Request, Response, Row, Source};
#[path = "ui_browse.rs"]
mod ui_browse;
#[path = "ui_bulk.rs"]
mod ui_bulk;
#[path = "ui_rules.rs"]
mod ui_rules;
#[path = "ui_sidebar.rs"]
mod ui_sidebar;
use serde_json::Value;
use ui_browse::{Browse, BrowseStop};
use ui_bulk::Prepared;
use ui_rules::PreparedRules;
use ui_sidebar::Summaries;

use crate::{
    cli::{ArticleCmd, BackupCmd, Command, FeedCmd, FolderCmd, Format, RuleCmd},
    engine::{Engine, now},
    output::time,
    resources::{self, Work},
};

pub fn run(engine: Arc<Engine>) -> Result<()> {
    let options = ui_options(&engine);
    let pending = engine.clone();
    let privacy = engine.clone();
    let mut state = Backend::new(engine);
    let browse = state.browse_stop.clone();
    let startup_hook =
        perch_app::probe::active().then_some(perch_app::probe::mark as fn(&'static str));
    perch_tui::run_with_privacy_hooks(
        move |request| state.request(request).map_err(|error| format!("{error:#}")),
        options,
        move || {
            pending.stop();
            pending.jobs.cancel_all();
            browse.shutdown();
        },
        startup_hook,
        Some(Box::new(move || privacy.privacy_epoch())),
    )?;
    Ok(())
}

fn ui_options(engine: &Engine) -> Options {
    let (active, privacy_epoch, privacy_held, recovery) = engine.ui_configuration();
    let (auto_mark_read_epoch, auto_mark_read_delay) = engine.auto_mark_read_policy();
    let theme = active
        .themes
        .get(&active.config.ui.theme)
        .and_then(|theme| serde_json::to_value(theme).ok())
        .unwrap_or_default();
    let config = serde_json::to_value(&active.config).unwrap_or_default();
    let keys = &active.config.ui.keybindings;
    let duration = |value: &str| {
        std::time::Duration::from_millis(
            config::duration_ms(value).expect("validated key timing") as u64
        )
    };
    Options {
        guide_delay: duration(&keys.guide_delay),
        key_timeout: duration(&keys.timeout),
        privacy_held,
        privacy_epoch,
        auto_mark_read_epoch,
        auto_mark_read_delay,
        read_only: engine.read_only || engine.storage_recovery().is_some(),
        config,
        keymap: serde_json::to_value(&active.keymap).unwrap_or_default(),
        theme,
        recovery: recovery.or_else(|| engine.storage_recovery()),
        ui_state: active
            .config
            .general
            .remember_ui
            .then(|| resources::read_state(&engine.paths.state))
            .flatten(),
    }
}

fn lock_messages(messages: &Mutex<Vec<String>>) -> std::sync::MutexGuard<'_, Vec<String>> {
    messages
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Backend {
    engine: Arc<Engine>,
    rows: Option<Snapshot>,
    browse: Option<Browse>,
    browse_stop: BrowseStop,
    next_token: u64,
    prepared: Option<Prepared>,
    prepared_rules: Option<PreparedRules>,
    prepared_import: Option<(PathBuf, Vec<u8>, u64)>,
    sidebar: Option<Sidebar>,
    summaries: Summaries,
    seen: u64,
    seen_config: u64,
    seen_config_error: Option<String>,
    seen_privacy_epoch: u64,
    active_refresh: Option<std::thread::JoinHandle<()>>,
    reported_refresh: bool,
    messages: Arc<Mutex<Vec<String>>>,
}

#[derive(Clone, PartialEq, Eq)]
struct SnapshotKey(String, Option<i64>, String, bool, bool);

#[derive(Clone)]
struct Sidebar {
    generation: u64,
    sources: Vec<Source>,
    titles: HashMap<i64, String>,
    visible: Option<usize>,
    unread: usize,
    unread_counts_pending: bool,
    last: Option<i64>,
    next: Option<i64>,
}
struct Snapshot {
    key: SnapshotKey,
    token: u64,
    view: storage::ListSnapshot,
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.engine.stop();
        self.engine.jobs.cancel_all();
        self.stop_browse();
        if let Some(worker) = self.active_refresh.take() {
            let _ = worker.join();
        }
    }
}

impl Backend {
    fn new(engine: Arc<Engine>) -> Self {
        Self {
            seen: engine.version(),
            seen_config: engine.config_version(),
            seen_config_error: engine.config_error(),
            seen_privacy_epoch: engine.privacy_epoch(),
            engine,
            rows: None,
            browse: None,
            browse_stop: BrowseStop::default(),
            next_token: 1,
            prepared: None,
            prepared_rules: None,
            prepared_import: None,
            sidebar: None,
            summaries: Summaries::default(),
            active_refresh: None,
            reported_refresh: false,
            messages: Arc::default(),
        }
    }

    fn clear_protected_view(&mut self) {
        self.stop_browse();
        self.rows = None;
        self.prepared = None;
        self.prepared_rules = None;
        self.prepared_import = None;
        self.sidebar = None;
        self.summaries = Summaries::default();
        lock_messages(&self.messages).clear();
        self.engine
            .clicked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn privacy_changed(&mut self) -> bool {
        let epoch = self.engine.privacy_epoch();
        if self.seen_privacy_epoch == epoch {
            return false;
        }
        self.clear_protected_view();
        self.seen_privacy_epoch = epoch;
        true
    }

    fn privacy_options(&mut self) -> Response {
        self.clear_protected_view();
        let options = ui_options(&self.engine);
        self.seen_privacy_epoch = options.privacy_epoch;
        Response::Options(options)
    }

    fn request(&mut self, request: Request) -> Result<Response> {
        let without_profile = matches!(request, Request::Poll)
            || matches!(&request,
            Request::Action{name,..} if matches!(name.as_str(),"reload"|"settings"|"config_set"|"diagnostics"|"focus"|"browse_cancel"));
        if !without_profile
            && (self.seen_privacy_epoch != self.engine.privacy_epoch()
                || self.engine.privacy_held())
        {
            return Ok(self.privacy_options());
        }
        if !matches!(request, Request::Poll | Request::AutoMarkRead { .. }) {
            self.engine.touched();
        }
        let response = match request {
            Request::Poll => {
                let _ = self.engine.poll_config();
                // The background scheduler may have noticed the failure first.
                // The retained error is the authoritative UI diagnostic.
                let diagnostic = self.engine.config_error();
                let reload_error = (diagnostic != self.seen_config_error)
                    .then(|| diagnostic.clone())
                    .flatten();
                self.seen_config_error = diagnostic;
                let config_version = self.engine.config_version();
                let reset = self.privacy_changed();
                if self.seen_config != config_version || reset {
                    self.seen_config = config_version;
                    self.sidebar = None;
                    if self.engine.privacy_held() {
                        self.clear_protected_view();
                    }
                    if let Some(message) = reload_error {
                        lock_messages(&self.messages).push(message);
                    }
                    return Ok(Response::Options(ui_options(&self.engine)));
                }
                if let Some(message) = reload_error {
                    return Ok(Response::Message(message));
                }
                if self.engine.privacy_held() {
                    self.clear_protected_view();
                    return Ok(Response::Idle);
                }
                if let Some(progress) = self.finish_browse() {
                    if self.engine.privacy_held()
                        || self.seen_privacy_epoch != self.engine.privacy_epoch()
                    {
                        return Ok(self.privacy_options());
                    }
                    return Ok(progress);
                }
                if let Some(handle) = self.active_refresh.take() {
                    if handle.is_finished() {
                        let _ = handle.join();
                    } else {
                        self.active_refresh = Some(handle);
                    }
                }
                let updating = self.active_refresh.is_some();
                if updating != self.reported_refresh {
                    self.reported_refresh = updating;
                    return Ok(Response::UpdateRunning(updating));
                }
                let clicks = std::mem::take(
                    &mut *self
                        .engine
                        .clicked
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                for id in clicks {
                    let _ = self
                        .engine
                        .open_article_for_epoch(id, self.seen_privacy_epoch);
                }
                if let Some(msg) = self
                    .messages
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pop()
                {
                    return Ok(Response::Message(msg));
                }
                if self.finish_unread_summary() {
                    return Ok(Response::Changed);
                }
                let ver = self.engine.version();
                if self.seen != ver {
                    self.seen = ver;
                    return Ok(Response::Changed);
                }
                Ok(Response::Idle)
            }
            Request::AutoMarkRead {
                id,
                read_epoch,
                policy_epoch,
                delay_ms,
                cancel,
            } => {
                if let Some((before, after, delta)) =
                    self.engine
                        .auto_mark_read(id, read_epoch, policy_epoch, delay_ms, cancel)?
                {
                    // Apply only an exact, contiguous decrement. Ingest, external edits
                    // or configuration races leave the existing refresh path in charge.
                    let contiguous = after == before.wrapping_add(1);
                    if contiguous {
                        self.summaries.mark_read(before, after, &delta);
                    }
                    // A committed archived-only article contributes nothing
                    // to global unread. Fetch the authoritative row and badges
                    // together rather than guessing a decrement in the UI.
                    let page = self.active_browse_token().and_then(|_| {
                        self.refresh_rows(&[id])
                            .ok()
                            .filter(|page| page.rows.iter().any(|row| row.id == id))
                    });
                    if page.is_some() && contiguous && self.seen == before {
                        self.seen = after;
                    }
                    // If the read-back failed, Poll still sees this version
                    // as unseen and retries normal resident-row hydration.
                    Ok(Response::AutoRead(page))
                } else {
                    Ok(Response::Idle)
                }
            }
            Request::Article(id) => self.engine.read(|db| {
                let item = db.article(id)?;
                let feed = db
                    .feed(item.entry.feed_id)
                    .map(|f| f.title)
                    .unwrap_or_default();
                let body = if item.entry.body.is_empty() {
                    item.entry.summary.clone()
                } else {
                    item.entry.body.clone()
                };
                let html = body.contains('<') && body.contains('>');
                Ok(Response::Article(Article {
                    row: row(&item, feed, String::new()),
                    body,
                    html,
                    url: item.entry.url,
                    author: item.entry.author,
                }))
            }),
            #[cfg(feature = "inline-images")]
            Request::SaveImage(image) => self
                .engine
                .with_privacy_permission(image.privacy_epoch, |_| {
                    perch_tui::save_image(&image).map_err(anyhow::Error::msg)
                }),
            Request::List {
                query,
                feed,
                offset,
                limit,
                sort,
                descending,
                cancel,
                incremental,
                reuse,
            } => self.list(
                SnapshotKey(query, feed, sort, descending, incremental),
                offset,
                limit,
                cancel,
                reuse,
            ),
            Request::Bulk {
                snapshot,
                selection,
                operation,
                value,
                phase,
                cancel,
            } => {
                if self.browse.is_some() {
                    bail!(
                        "The browse range is not established. Wait for the total or reload the view."
                    );
                }
                self.bulk(ui_bulk::BulkRequest {
                    snapshot,
                    selection,
                    operation,
                    value,
                    phase,
                    cancel,
                })
            }
            Request::Action { name, value, .. } if name == "browse_cancel" => {
                Ok(self.cancel_browse(value.parse().ok()))
            }
            Request::Action {
                name, ids, value, ..
            } if name == "refresh_rows" => {
                let sent = value.parse::<u64>().ok();
                if sent.is_none() || sent != self.active_browse_token() {
                    return Ok(Response::Idle);
                }
                self.refresh_rows(&ids).map(Response::List)
            }
            Request::Action {
                name,
                ids,
                feed,
                value,
            } => self.action(&name, &ids, feed, &value),
        };
        if !without_profile
            && (self.seen_privacy_epoch != self.engine.privacy_epoch()
                || self.engine.privacy_held())
        {
            return Ok(self.privacy_options());
        }
        response
    }

    fn list(
        &mut self,
        mut key: SnapshotKey,
        offset: usize,
        limit: usize,
        cancel: Arc<AtomicBool>,
        reuse: bool,
    ) -> Result<Response> {
        let settings = self.engine.settings();
        let default_sort = settings.config.ui.articles.sort;
        let default_desc = settings.config.ui.articles.order != "asc";
        if key.2 == default_sort
            && key.3 == default_desc
            && let Some(id) = key.0.trim().strip_prefix("search:")
            && let Some(saved) = settings.searches.into_iter().find(|search| search.id == id)
        {
            if let Some(sort) = saved.sort {
                key.2 = sort;
            }
            if let Some(order) = saved.order {
                key.3 = order != "asc";
            }
        }
        self.listing(key, offset, limit, cancel, reuse)
    }

    fn token(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        token
    }

    fn finish_unread_summary(&mut self) -> bool {
        let changed =
            self.summaries
                .poll(&self.engine.paths.db, self.engine.version(), Instant::now());
        if changed {
            self.sidebar = None;
        }
        changed
    }

    fn load_sidebar(&mut self) -> Result<Sidebar> {
        let _timing = perch_app::probe::span("browse_sidebar");
        // Initial loading also schedules the summary, while Poll handles
        // invalidation after unrelated changes without requiring a scroll.
        self.finish_unread_summary();
        let engine = &self.engine;
        let generation = engine.version();
        let sidebar = if self
            .sidebar
            .as_ref()
            .is_none_or(|cache| cache.generation != generation)
        {
            let count_settings = engine.settings();
            let known_total = self.summaries.total(generation);
            let (feeds, total, folders) = engine.read(|db| {
                let total = match known_total {
                    Some(total) => total,
                    None => db.unread()?,
                };
                Ok((db.feeds()?, total, db.folder_counts()?))
            })?;
            if known_total.is_none() && generation == engine.version() {
                self.summaries.record_total(generation, total);
            }
            let fallback = storage::UnreadCounts::default();
            let measured = self.summaries.counts();
            let counts = measured.unwrap_or(&fallback);
            let mut sources = Vec::new();
            let mut last_refresh = None;
            let mut next_refresh = None;
            let feed_titles: HashMap<_, _> =
                feeds.iter().map(|f| (f.id, f.title.clone())).collect();
            for feed in feeds.iter().filter(|feed| !feed.archived) {
                let count = counts.feeds.get(&feed.id).copied().unwrap_or(0).max(0) as usize;
                let plan = crate::engine::feed_deadline(feed, &count_settings, now());
                let error = if feed.failures > 0 {
                    Some(format!("{} unsuccessful updates", feed.failures))
                } else if crate::engine::feed_stale(feed, &count_settings, now()) {
                    Some("Feed may be stale".into())
                } else {
                    None
                };
                last_refresh = last_refresh.max(feed.last_fetch);
                if plan != NEVER && plan > 0 {
                    next_refresh = Some(next_refresh.map_or(plan, |last: i64| last.min(plan)));
                }
                // The TUI owns hide-empty so it can reveal newly placed feeds.
                {
                    sources.push(Source {
                        folder_counts: (0, 0),
                        feed: Some(feed.id),
                        query: String::new(),
                        title: feed.title.clone(),
                        path: feed
                            .folder
                            .split('/')
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect(),
                        visible: measured.map(|c| {
                            c.visible_feeds.get(&feed.id).copied().unwrap_or_default() as usize
                        }),
                        unread: count,
                        pinned: feed.pinned,
                        paused: feed.paused,
                        error,
                    });
                }
            }
            for (path, subscriptions, children) in folders {
                let query = format!("folder:{}", quote(&path));
                let count = counts.folders.get(&path).copied().unwrap_or(0).max(0) as usize;
                let mut pieces: Vec<_> = path.split('/').map(str::to_owned).collect();
                let title = pieces.pop().unwrap_or_else(|| path.clone());
                sources.push(Source {
                    query,
                    title,
                    path: pieces,
                    folder_counts: (subscriptions, children),
                    visible: measured.map(|c| {
                        c.visible_folders.get(&path).copied().unwrap_or_default() as usize
                    }),
                    unread: count,
                    ..Source::default()
                });
            }
            sources.sort_by_key(|f| (!f.pinned, f.path.clone(), f.title.to_lowercase()));
            for entry in count_settings.searches {
                sources.push(Source {
                    query: format!("search:{}", entry.id),
                    title: entry.name,
                    path: std::iter::once("Saved Searches".into())
                        .chain(entry.group)
                        .collect(),
                    ..Source::default()
                });
            }
            Sidebar {
                generation,
                sources,
                titles: feed_titles,
                visible: measured.map(|c| c.visible as usize),
                unread: total.max(0) as usize,
                unread_counts_pending: measured.is_none(),
                last: last_refresh,
                next: next_refresh,
            }
        } else {
            self.sidebar.take().expect("checked sidebar generation")
        };
        self.sidebar = Some(sidebar.clone());
        Ok(sidebar)
    }

    fn refresh_rows(&mut self, ids: &[i64]) -> Result<Page> {
        let sidebar = self.load_sidebar()?;
        let cancel = AtomicBool::new(false);
        let mut rows = Vec::with_capacity(ids.len());
        let current = self.rows.as_ref();
        self.engine.read(|db| {
            if let Some(current) = current {
                let mut slots = Vec::new();
                for id in ids {
                    if let Some(index) = current.view.position(*id)? {
                        slots.push(index);
                    }
                }
                slots.sort_unstable();
                slots.dedup();
                // Normally the current resident frame occupies one contiguous range. Avoid
                // opening a SQLite cursor per row when updates refresh a whole frame.
                for group in slots.chunk_by(|a, b| a.checked_add(1) == Some(*b)) {
                    let offset = group[0];
                    rows.extend(
                        current
                            .view
                            .page(db, offset, group.len(), &cancel)?
                            .into_iter()
                            .map(|slot| slot_row(slot, &sidebar)),
                    );
                }
            } else if let Some(browse) = &self.browse {
                let wanted: std::collections::HashSet<_> = ids.iter().copied().collect();
                let slots = browse
                    .prefix
                    .iter()
                    .filter(|slot| wanted.contains(&slot.article.id))
                    .cloned()
                    .collect::<Vec<_>>();
                rows.extend(
                    db.refresh_snapshot_rows(&slots, &cancel)?
                        .into_iter()
                        .map(|slot| slot_row(slot, &sidebar)),
                );
            } else {
                rows.extend(db.articles_by_id(ids)?.iter().map(|a| {
                    row(
                        a,
                        sidebar
                            .titles
                            .get(&a.entry.feed_id)
                            .cloned()
                            .unwrap_or_default(),
                        a.matched.join(", "),
                    )
                }));
            }
            Ok(())
        })?;
        Ok(Page {
            rows,
            sources: sidebar.sources,
            visible: sidebar.visible,
            unread: sidebar.unread,
            unread_counts_pending: sidebar.unread_counts_pending,
            last_refresh: sidebar.last,
            next_refresh: sidebar.next,
            total: current.map(|v| v.view.total()),
            snapshot: self.active_browse_token(),
            building: self.browse.as_ref().is_some_and(Browse::building),
        })
    }

    fn action(
        &mut self,
        name: &str,
        ids: &[i64],
        feed: Option<i64>,
        value: &str,
    ) -> Result<Response> {
        let engine = &self.engine;
        let format = Format::Table;
        let selected_feed = || feed.context("Select a subscription first.");
        let call = |command| engine.execute(command, format, true, engine.read_only);
        let read_scope = |criteria| {
            engine.read(|db| {
                Ok(db
                    .list(&criteria)?
                    .into_iter()
                    .map(|a| a.id)
                    .collect::<Vec<_>>())
            })
        };
        match name {
            "view" | "read" | "hide_read" | "unread" | "star" | "unstar" | "later" | "unlater"
            | "hide" | "unhide" | "confirm" | "tag_add" | "tag_remove" | "tag_patch" | "reset" => {
                guard(engine)?;
                let action = match name {
                    "view" => Change::Open,
                    "read" => Change::Read(true),
                    "hide_read" => Change::HideRead,
                    "unread" => Change::Read(false),
                    "star" => Change::Star(true),
                    "unstar" => Change::Star(false),
                    "later" => Change::Later(true),
                    "unlater" => Change::Later(false),
                    "hide" => Change::Hide(true),
                    "unhide" => Change::Hide(false),
                    "confirm" => Change::Acknowledge,
                    "tag_add" => Change::AddTag(value.into()),
                    "tag_remove" => Change::RemoveTag(value.into()),
                    "tag_patch" => ui_bulk::tag_patch(value)?,
                    _ => Change::Reset,
                };
                Ok(Response::Message(format!(
                    "Updated {} articles.",
                    engine.change(ids, action)?
                )))
            }
            "feed_read" | "all_read" => {
                guard(engine)?;
                let filter = SearchOptions {
                    feed_id: if name == "feed_read" {
                        Some(selected_feed()?)
                    } else {
                        None
                    },
                    unread: true,
                    ..engine.search_options(String::new())
                };
                let matching = read_scope(filter)?;
                Ok(Response::Message(format!(
                    "Updated {} articles.",
                    engine.change(&matching, Change::Read(true))?
                )))
            }
            "undo" | "redo" | "delete" | "forget" => {
                let command = match name {
                    "undo" => ArticleCmd::Undo,
                    "redo" => ArticleCmd::Redo,
                    _ => ArticleCmd::Delete {
                        ids: ids.to_vec(),
                        forget: name == "forget",
                        yes: true,
                    },
                };
                action_output(call(Command::Article(command))?)
            }
            "feed_discover" => {
                let args: Value = serde_json::from_str(value)?;
                let url = args["url"].as_str().context("Missing subscription URL")?;
                let auth = args["auth"].as_str().map(str::to_owned);
                let find_existing = |target: &str| -> Result<Option<storage::Feed>> {
                    let Some(normalized) = perch_core::subscription_url(target) else {
                        return Ok(None);
                    };
                    engine.read(|db| {
                        Ok(db
                            .feeds()?
                            .into_iter()
                            .find(|f| f.auth == auth && f.url == normalized))
                    })
                };
                let direct = find_existing(url)?;
                if let Some(existing) = direct.as_ref().filter(|f| !f.archived) {
                    return panel(
                        "Already subscribed",
                        vec![format!("{} {}", existing.id, existing.title)],
                    );
                }
                let candidates = engine.discover_subscription(url.to_owned(), auth.clone())?;
                if candidates.is_empty()
                    && let Some(existing) = direct
                {
                    return panel("Restore subscription", vec![existing.folder]);
                }
                if candidates.len() == 1
                    && let Some(existing) = find_existing(&candidates[0])?
                {
                    if !existing.archived {
                        return panel(
                            "Already subscribed",
                            vec![format!("{} {}", existing.id, existing.title)],
                        );
                    }
                    return panel(
                        "Restore subscription",
                        vec![existing.folder, candidates[0].clone()],
                    );
                }
                if candidates.len() > 1 {
                    let archived = engine.read(|db| {
                        Ok(db
                            .feeds()?
                            .into_iter()
                            .filter(|f| f.archived && f.auth == auth)
                            .map(|f| (f.url, f.folder))
                            .collect::<std::collections::HashMap<_, _>>())
                    })?;
                    return Ok(Response::FeedChoices(
                        candidates
                            .into_iter()
                            .map(|url| {
                                let folder = perch_core::subscription_url(&url)
                                    .and_then(|key| archived.get(&key).cloned());
                                (url, folder)
                            })
                            .collect(),
                    ));
                }
                panel("Available feeds", candidates)
            }
            "feed_add" => {
                #[derive(serde::Deserialize)]
                struct Add {
                    url: String,
                    title: Option<String>,
                    folder: Option<String>,
                    auth: Option<String>,
                    offline: Option<bool>,
                    candidate: Option<usize>,
                    expected_candidate: Option<String>,
                }
                let args = if value.starts_with('{') {
                    serde_json::from_str::<Add>(value).context("Invalid subscription options.")?
                } else {
                    Add {
                        url: value.to_owned(),
                        title: None,
                        folder: None,
                        auth: None,
                        offline: None,
                        candidate: None,
                        expected_candidate: None,
                    }
                };
                let target_url = args.expected_candidate.as_deref().unwrap_or(&args.url);
                if let Some(normalized) = perch_core::subscription_url(target_url)
                    && let Some(existing) = engine.read(|db| {
                        Ok(db
                            .feeds()?
                            .into_iter()
                            .find(|f| !f.archived && f.auth == args.auth && f.url == normalized))
                    })?
                {
                    return panel(
                        "Already subscribed",
                        vec![format!("{} {}", existing.id, existing.title)],
                    );
                }
                let result = engine.execute(
                    Command::Feed(FeedCmd::Add {
                        url: args.url,
                        title: args.title,
                        folder: args.folder,
                        auth: args.auth,
                        offline: args.offline.unwrap_or(false),
                        candidate: args.candidate,
                        expected_candidate: args.expected_candidate,
                    }),
                    Format::Json,
                    true,
                    engine.read_only,
                )?;
                if let Ok(Value::Array(candidates)) = serde_json::from_str::<Value>(&result.stdout)
                {
                    return panel(
                        "Available feeds",
                        candidates
                            .iter()
                            .filter_map(|c| c.get("url").and_then(Value::as_str).map(str::to_owned))
                            .collect(),
                    );
                }
                if result.code == 0
                    && let Ok(data) = serde_json::from_str::<Value>(&result.stdout)
                    && let Some(id) = data["feed_id"].as_i64().or_else(|| data["id"].as_i64())
                {
                    return Ok(Response::FeedPlaced(id));
                }
                action_output(result)
            }
            "feed_remove" | "feed_pause" | "feed_resume" => {
                let id = selected_feed()?;
                action_output(call(Command::Feed(match name {
                    "feed_pause" => FeedCmd::Pause { id },
                    "feed_resume" => FeedCmd::Resume { id },
                    _ => FeedCmd::Remove {
                        id,
                        permanent: false,
                        yes: false,
                    },
                }))?)
            }
            "feed_apply_move" => {
                let out = call(Command::Feed(FeedCmd::ApplyMove {
                    id: selected_feed()?,
                }))?;
                let _ = action_output(out)?;
                Ok(Response::Message("Subscription address updated.".into()))
            }
            "feed_set" | "feed_edit" | "feed_move" | "feed_pin" | "feed_unpin" => {
                let out = call(Command::Feed(FeedCmd::Edit {
                    id: selected_feed()?,
                    title: (name == "feed_edit").then(|| value.into()),
                    folder: (name == "feed_move").then(|| value.into()),
                    url: None,
                    pinned: match name {
                        "feed_pin" => Some(true),
                        "feed_unpin" => Some(false),
                        _ => None,
                    },
                    auth: None,
                    settings: if name == "feed_set" {
                        vec![value.to_owned()]
                    } else {
                        Vec::new()
                    },
                }))?;
                if name == "feed_move" && out.code == 0 {
                    return Ok(Response::FeedPlaced(selected_feed()?));
                }
                let response = action_output(out)?;
                if name == "feed_set" {
                    Ok(Response::Message("Subscription setting saved.".into()))
                } else {
                    Ok(response)
                }
            }
            "folder_remove" => action_output(call(Command::Feed(FeedCmd::Folder {
                command: FolderCmd::Remove {
                    path: value.into(),
                    unfile: false,
                },
            }))?),
            "folder_rename" => action_output(call(Command::Feed(FeedCmd::Folder {
                command: {
                    let (old, new) = value
                        .split_once(" -> ")
                        .context("Enter the existing and new folder as: Old -> New.")?;
                    FolderCmd::Rename {
                        path: old.into(),
                        new_path: new.into(),
                    }
                },
            }))?),
            "feed_info" | "feed_settings" => {
                let id = selected_feed()?;
                let output = engine.execute(
                    Command::Feed(FeedCmd::Show { id, history: false }),
                    Format::Json,
                    true,
                    engine.read_only,
                )?;
                if output.code != 0 {
                    bail!("{}", output.stderr);
                }
                let row: Value = serde_json::from_str(&output.stdout)?;
                let mut lines = vec![
                    row["title"].as_str().unwrap_or("Subscription").to_owned(),
                    format!(
                        "Next: {} ({})",
                        row["next_fetch"].as_str().unwrap_or("none"),
                        row["next_fetch_reason"].as_str().unwrap_or("unknown")
                    ),
                ];
                if row["stale"] == true {
                    lines.push("Feed may be stale".into());
                }
                if let Some(url) = row["pending_move"].as_str() {
                    lines.push(format!("Permanent move proposed: {url}"));
                    lines.push("Press m in Subscription settings to apply.".into());
                }
                if let Some(settings) = row["effective_settings"].as_object() {
                    for (key, effective) in settings {
                        lines.push(format!(
                            "{key}: {} ({})",
                            effective["value"],
                            effective["source"].as_str().unwrap_or("unknown")
                        ));
                    }
                }
                if name == "feed_info" {
                    lines.push("Fetch history".into());
                    lines.extend(stdout_lines(call(Command::Feed(FeedCmd::Show {
                        id,
                        history: true,
                    }))?)?);
                }
                panel(
                    if name == "feed_settings" {
                        "Subscription settings"
                    } else {
                        "Subscription"
                    },
                    lines,
                )
            }
            "feed_search" => {
                let query = perch_core::normalize(value);
                let lines = engine.read(|db| {
                    Ok(db
                        .feeds()?
                        .into_iter()
                        .filter(|f| !f.archived && perch_core::normalize(&f.title).contains(&query))
                        .map(|f| format!("{}  {}", f.id, f.title))
                        .collect())
                })?;
                panel("Subscriptions", lines)
            }
            "import_preview" => {
                self.prepared_import = None;
                let path = PathBuf::from(value);
                let generation = engine.version();
                let bytes = Engine::read_import_contents(&path, None)?;
                let work = crate::jobs::Progress {
                    cancel: engine.shutdown_flag(),
                    ..Default::default()
                };
                let result =
                    engine.import_contents(&bytes, true, Format::Json, Some(&work), None)?;
                if generation != engine.version() {
                    bail!("The profile changed while preparing the import. Preview it again.");
                }
                self.prepared_import = Some((path, bytes, generation));
                panel("OPML import preview", stdout_lines(result)?)
            }
            "import" => {
                guard(engine)?;
                let (_, bytes, generation) = self
                    .prepared_import
                    .take()
                    .filter(|(path, _, _)| path == std::path::Path::new(value))
                    .context("Preview this import before applying.")?;
                let work = crate::jobs::Progress {
                    cancel: engine.shutdown_flag(),
                    ..Default::default()
                };
                action_output(engine.import_contents(
                    &bytes,
                    false,
                    Format::Json,
                    Some(&work),
                    Some(generation),
                )?)
            }
            "update" => {
                if value == "cancel" {
                    engine.cancel_fetch();
                    return Ok(Response::Message("Cancellation requested.".into()));
                }
                guard(engine)?;
                if self
                    .active_refresh
                    .as_ref()
                    .is_some_and(|thread| !thread.is_finished())
                {
                    return Ok(Response::Message("An update is already running.".into()));
                }
                let scope = match value {
                    "all" => Scope::All,
                    "due" => Scope::Due,
                    "retry" => Scope::Failed,
                    _ => feed.map_or(Scope::All, Scope::One),
                };
                let force = value == "force";
                let engine = engine.clone();
                let messages = self.messages.clone();
                self.active_refresh = Some(
                    std::thread::Builder::new()
                        .name("perch-manual-update".into())
                        .spawn(move || {
                            let text = match engine.refresh(scope, force) {
                                Ok(report) => format!(
                                    "Checked {} feeds: {} new, {} updated, {} failed.",
                                    report.len(),
                                    report.iter().map(|r| r.added).sum::<usize>(),
                                    report.iter().map(|r| r.updated).sum::<usize>(),
                                    report.iter().filter(|r| r.code != 0).count()
                                ),
                                Err(err) => format!("{err:#}"),
                            };
                            messages
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(text);
                        })?,
                );
                Ok(Response::Message("Update started.".into()))
            }
            "open" => {
                for id in ids {
                    engine.open_article_for_epoch(*id, self.seen_privacy_epoch)?;
                }
                Ok(Response::Changed)
            }
            "open_url" => {
                engine.open_web(value, self.seen_privacy_epoch)?;
                Ok(Response::Idle)
            }
            "copy" => {
                engine.copy_text(value, self.seen_privacy_epoch)?;
                Ok(Response::Message("Copied.".into()))
            }
            "copy_articles" => {
                let text = engine.read(|db| {
                    let mut lines = Vec::new();
                    for id in ids {
                        let item = db.article(*id)?;
                        let line = match value {
                            "markdown" => format!(
                                "[{}]({})",
                                item.entry.title.replace('[', "\\[").replace(']', "\\]"),
                                item.entry.url
                            ),
                            "feed" => db
                                .feed(item.entry.feed_id)
                                .ok()
                                .filter(|f| f.auth.is_none())
                                .map(|f| f.url)
                                .unwrap_or_default(),
                            _ => item.entry.url,
                        };
                        lines.push(line);
                    }
                    Ok(lines.join("\n"))
                })?;
                engine.copy_text(&text, self.seen_privacy_epoch)?;
                Ok(Response::Message("Copied articles.".into()))
            }
            "image" => {
                let shared = ids.first().is_some_and(|id| {
                    engine
                        .read(|db| {
                            let article = db.article(*id)?;
                            let feed = db.feed(article.entry.feed_id)?;
                            Ok(feed.auth.is_none()
                                && feed
                                    .settings
                                    .get("persist_content_override")
                                    .and_then(Value::as_bool)
                                    != Some(false))
                        })
                        .unwrap_or(false)
                }) && !perch_fetch::sensitive_url(value);
                let capacity = config::size_bytes(&engine.settings().config.cache.max_size)
                    .unwrap_or_default();
                if shared
                    && capacity != 0
                    && let Ok(Some(hit)) = engine.resources.read_image(&engine.paths.cache, value)
                {
                    return Ok(Response::Image(hit));
                }
                let bytes = engine.fetch_image(value)?;
                if shared && !engine.read_only && capacity != 0 {
                    let _ =
                        engine
                            .resources
                            .write_image(&engine.paths.cache, value, &bytes, capacity);
                }
                Ok(Response::Image(bytes))
            }
            "ui_state_save" => {
                engine.save_ui_state(value)?;
                Ok(Response::Idle)
            }
            "focus" => {
                engine.focused.store(value == "true", Ordering::Release);
                Ok(Response::Idle)
            }
            "reload" => {
                let _ = engine.poll_config();
                Ok(Response::Options(ui_options(engine)))
            }
            "settings" => {
                let (settings, generation, pending) = engine.settings_view();
                let cfg = serde_json::to_value(&settings.config)?;
                let mut lines = vec![format!("Active configuration generation: {generation}")];
                if pending {
                    lines.push(
                        "Candidate waiting to be applied; active settings are shown below.".into(),
                    );
                }
                if let Some(error) = engine.config_error() {
                    lines.push(error);
                }
                setting_rows(&cfg, "", &settings, &mut lines);
                panel("Settings · Value · Source", lines)
            }
            "config_set" => {
                if engine.read_only {
                    bail!("This reader is read-only.");
                }
                let (key, literal) = value
                    .split_once('=')
                    .context("Use dot.separated.setting=value.")?;
                let edit = config::Edit::open(&engine.paths.config, "config.toml")?;
                let mut doc = edit.document()?;
                let parsed: toml_edit::DocumentMut =
                    format!("setting = {}", literal.trim()).parse()?;
                let replacement = parsed
                    .get("setting")
                    .filter(|_| parsed.len() == 1)
                    .context("Enter a single TOML value.")?
                    .clone();
                let parts: Vec<_> = key.trim().split('.').collect();
                if parts.iter().any(|part| {
                    part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                }) {
                    bail!("Invalid setting path.");
                }
                let (last, parents) = parts.split_last().context("Missing setting path.")?;
                let mut table = doc.as_table_mut();
                for part in parents {
                    if !table.contains_key(part) {
                        table.insert(part, toml_edit::Item::Table(toml_edit::Table::new()));
                    }
                    table = table
                        .get_mut(part)
                        .and_then(toml_edit::Item::as_table_mut)
                        .context("This setting is not a table.")?;
                }
                table.insert(last, replacement);
                edit.save(&doc.to_string())?;
                if engine.poll_config().unwrap_or_default() {
                    Ok(Response::Options(ui_options(engine)))
                } else {
                    // The normal reload path activates a stable candidate.
                    // Do not tell the terminal it is active before it is.
                    Ok(Response::Message(
                        "Settings saved. Perch will check for changes.".into(),
                    ))
                }
            }
            "rules" => panel(
                "Rules",
                stdout_lines(engine.rule(RuleCmd::List, Format::Json, None)?)?,
            ),
            "rule_test" => {
                self.prepared_rules = None;
                let (plan, lines) = PreparedRules::build(engine, ids, value)?;
                self.prepared_rules = Some(plan);
                panel("Rule preview", lines)
            }
            "rule_apply" => {
                let plan = self
                    .prepared_rules
                    .take()
                    .context("Review a rule preview before applying.")?;
                let count = plan.commit(engine, ids, value)?;
                panel(
                    "Rule changes",
                    vec![format!("Changed {count} articles. Undo is available.")],
                )
            }
            "diagnostics" => {
                let mut lines = engine.feed_diagnostics().unwrap_or_default();
                lines.extend(stdout_lines(engine.execute(
                    Command::Doctor,
                    Format::Json,
                    true,
                    engine.read_only,
                )?)?);
                panel("Diagnostics", lines)
            }
            "notifications" => {
                let lines = engine.read(|db| {
                    Ok(db
                        .notifications()?
                        .into_iter()
                        .map(|notification| {
                            format!(
                                "{}  #{}  {}  {}",
                                time(notification.at).as_str().unwrap_or(""),
                                notification.article_id,
                                notification.result,
                                notification.reason
                            )
                        })
                        .collect())
                })?;
                panel("Notification history", lines)
            }
            "backups" => panel(
                "Backups",
                stdout_lines(engine.execute(
                    Command::Backup(BackupCmd::List),
                    Format::Json,
                    true,
                    engine.read_only,
                )?)?,
            ),
            "backup_restore" => panel(
                "Restore a profile",
                vec!["Close the TUI, then run perch backup restore FILE --yes.".into()],
            ),
            "backup_create" => {
                guard(engine)?;
                let work = crate::jobs::Progress {
                    cancel: engine.shutdown_flag(),
                    ..Default::default()
                };
                action_output(engine.backup_observed(
                    BackupCmd::Create {
                        path: (!value.is_empty()).then(|| PathBuf::from(value)),
                        include_history: false,
                        include_ui_state: false,
                    },
                    format,
                    Some(&work),
                )?)
            }
            "tags" => {
                let mut counts = BTreeMap::<String, usize>::new();
                for id in ids {
                    let article = engine.read(|db| Ok(db.article(*id)?))?;
                    for tag in article.tags {
                        *counts.entry(tag).or_default() += 1;
                    }
                }
                panel(
                    "Tags",
                    counts
                        .into_iter()
                        .map(|(tag, count)| format!("{tag}  {count}"))
                        .collect(),
                )
            }
            "details" => {
                let Some(id) = ids.first() else {
                    bail!("Select an article first.");
                };
                panel(
                    "Article details",
                    stdout_lines(engine.execute(
                        Command::Article(ArticleCmd::Show {
                            id: *id,
                            mark_read: false,
                            sources: true,
                        }),
                        Format::Json,
                        true,
                        engine.read_only,
                    )?)?,
                )
            }
            _ => bail!("Unknown action: {name}"),
        }
    }
}

fn setting_rows(value: &Value, key: &str, settings: &config::ConfigSet, lines: &mut Vec<String>) {
    if let Some(fields) = value.as_object() {
        for (field, x) in fields {
            let name = if key.is_empty() {
                field.clone()
            } else {
                format!("{key}.{field}")
            };
            if field == "secret" || field == "url_ref" {
                lines.push(format!(
                    "{name} = [reference]  ·  {}",
                    settings.source_of(&name)
                ));
                continue;
            }
            setting_rows(x, &name, settings, lines);
        }
    } else if !key.is_empty() {
        lines.push(format!("{key} = {value}  ·  {}", settings.source_of(key)));
    }
}

fn guard(engine: &Engine) -> Result<()> {
    if engine.read_only {
        bail!("This reader is read-only.");
    }
    engine.allow_work(Work::Small)?;
    if engine.in_recovery()
        && let Some(message) = engine.config_error()
    {
        bail!("Configuration recovery mode: {message}");
    }
    Ok(())
}

fn slot_row(slot: storage::SnapshotRow, sidebar: &Sidebar) -> Row {
    let item = slot.article;
    let mut result = row(
        &item,
        sidebar
            .titles
            .get(&item.entry.feed_id)
            .cloned()
            .unwrap_or_default(),
        item.matched.join(", "),
    );
    if slot.removed {
        result.title = "[No longer available]".into();
        result.removed = true;
    }
    result
}

fn row(item: &storage::Article, feed: String, matched: String) -> Row {
    Row {
        id: item.id,
        title: item.entry.title.clone(),
        feed,
        feed_id: item.entry.feed_id,
        fetched: item.fetched,
        published: item.entry.published,
        updated: item.updated,
        read_epoch: item.read_epoch,
        read: item.read_at.is_some(),
        starred: item.starred,
        read_later: item.read_later,
        hidden: item.hidden,
        unconfirmed: item.unconfirmed,
        score: item.score,
        tags: item.tags.clone(),
        matched,
        removed: false,
    }
}

fn options_for_view(engine: &Engine, key: &SnapshotKey) -> SearchOptions {
    let text = key.0.trim();
    let mut options = engine.search_options(
        if key.4
            && perch_core::normalize(text).chars().count() == 1
            && !matches!(text, "(" | ")" | "\"" | "-")
        {
            format!("title:{}", quote(text))
        } else {
            key.0.clone()
        },
    );
    options.feed_id = key.1;
    options.sort = key.2.clone();
    options.ascending = !key.3;
    options
}
fn quote(input: &str) -> String {
    serde_json::to_string(input).unwrap_or_else(|_| "\"\"".into())
}

fn action_output(out: Output) -> Result<Response> {
    if out.code != 0 && out.code != 7 {
        bail!("{}", out.stderr);
    }
    let rows = out.stdout.lines().count();
    if rows <= 2 && !out.stdout.trim().is_empty() {
        Ok(Response::Message(
            out.stdout.lines().last().unwrap_or_default().into(),
        ))
    } else {
        Ok(Response::Changed)
    }
}

fn stdout_lines(out: Output) -> Result<Vec<String>> {
    if out.code != 0 && out.code != 7 {
        bail!("{}", out.stderr);
    }
    Ok(out.stdout.lines().map(str::to_owned).collect())
}

fn panel(title: &str, lines: Vec<String>) -> Result<Response> {
    Ok(Response::Panel {
        title: title.into(),
        lines,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn quoted_folder_escapes_spaces_and_quotes() {
        assert_eq!(super::quote("x/a \"b\""), "\"x/a \\\"b\\\"\"");
    }

    #[test]
    fn saved_search_explicit_sort_overrides_published_default() {
        use super::{Backend, Engine, Request, Response};
        use perch_app::config::{Options, Paths};
        use perch_storage::{Entry, Feed};
        use std::{
            fs,
            sync::{Arc, atomic::AtomicBool},
        };

        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(&Options {
            config_dir: Some(temp.path().join("config")),
            data_dir: Some(temp.path().join("data")),
            ..Default::default()
        })
        .unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(
            paths.config.join("searches.toml"),
            "schema_version = 1\n[[searches]]\nid = \"by-title\"\nname = \"By Title\"\nquery = \"is:unread\"\nsort = \"title\"\norder = \"asc\"\n",
        )
        .unwrap();
        let engine = Arc::new(Engine::new(paths, false).unwrap());
        engine.ensure_database().unwrap();
        engine
            .write(|db| {
                let fid = db.add_feed(&Feed {
                    url: "https://example.invalid/feed.xml".into(),
                    title: "Example".into(),
                    ..Feed::default()
                })?;
                for (id, title, published) in [
                    ("1", "Zeta", 3_000_000),
                    ("2", "Alpha", 1_000_000),
                    ("3", "Middle", 2_000_000),
                ] {
                    db.ingest(
                        fid,
                        &[Entry {
                            external_id: Some(id.into()),
                            title: title.into(),
                            url: format!("https://example.invalid/{id}"),
                            published: Some(published),
                            ..Entry::default()
                        }],
                        4_000_000,
                    )?;
                }
                Ok(())
            })
            .unwrap();
        let mut backend = Backend::new(engine);
        let Response::List(page) = backend
            .request(Request::List {
                query: "search:by-title".into(),
                feed: None,
                offset: 0,
                limit: 10,
                sort: "published".into(),
                descending: true,
                cancel: Arc::new(AtomicBool::new(false)),
                incremental: false,
                reuse: false,
            })
            .unwrap()
        else {
            panic!("expected list response");
        };
        let titles: Vec<_> = page.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, vec!["Alpha", "Middle", "Zeta"]);
    }

    #[test]
    fn feed_discover_detects_single_candidate_duplicate_and_archived_restore() {
        use super::{Backend, Engine, Request, Response};
        use perch_app::config::{Options, Paths};
        use perch_storage::Feed;
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::Arc,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for i in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = format!(
                    "<html><head><link rel=\"alternate\" type=\"application/rss+xml\" href=\"http://{addr}/rss.xml\"></head><body>hi</body></html>"
                );
                let body = if i == 2 {
                    body.replace("</head>",r#"<link rel="alternate" type="application/rss+xml" href="/second.xml"></head>"#)
                } else {
                    body
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(&Options {
            config_dir: Some(temp.path().join("config")),
            data_dir: Some(temp.path().join("data")),
            ..Default::default()
        })
        .unwrap();
        let engine = Arc::new(Engine::new(paths, false).unwrap());
        engine.ensure_database().unwrap();
        let feed_url = format!("http://{addr}/rss.xml");
        let fid = engine
            .write(|db| {
                Ok(db.add_feed(&Feed {
                    url: feed_url.clone(),
                    title: "Existing Feed".into(),
                    folder: "Tech".into(),
                    ..Feed::default()
                })?)
            })
            .unwrap();
        let mut backend = Backend::new(engine.clone());
        let site_payload =
            serde_json::json!({"url": format!("http://{addr}/"), "auth": null}).to_string();
        let Response::Panel { title, lines } = backend
            .request(Request::Action {
                name: "feed_discover".into(),
                ids: vec![],
                feed: None,
                value: site_payload.clone(),
            })
            .unwrap()
        else {
            panic!("expected panel");
        };
        assert_eq!(title, "Already subscribed");
        assert_eq!(lines, vec![format!("{fid} Existing Feed")]);

        engine.write(|db| Ok(db.remove_feed(fid, false)?)).unwrap();
        let Response::Panel { title, lines } = backend
            .request(Request::Action {
                name: "feed_discover".into(),
                ids: vec![],
                feed: None,
                value: site_payload.clone(),
            })
            .unwrap()
        else {
            panic!("expected restore panel");
        };
        assert_eq!(title, "Restore subscription");
        assert_eq!(lines, vec!["Tech".to_owned(), feed_url.clone()]);
        let Response::FeedChoices(choices) = backend
            .request(Request::Action {
                name: "feed_discover".into(),
                ids: vec![],
                feed: None,
                value: site_payload,
            })
            .unwrap()
        else {
            panic!("expected choices")
        };
        assert_eq!(choices.len(), 2);
        assert!(choices.contains(&(feed_url, Some("Tech".into()))));
        assert!(choices.contains(&(format!("http://{addr}/second.xml"), None)));
        server.join().unwrap();
    }

    #[cfg(feature = "inline-images")]
    #[test]
    fn restricted_and_stale_image_requests_cannot_create_user_files() {
        use super::{Backend, Engine, Request, Response};
        use perch_app::config::{Options, Paths};
        use perch_storage::Store;
        use perch_tui::ImageSave;
        use std::{
            fs,
            sync::Arc,
            time::{Duration, Instant},
        };

        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(&Options {
            config_dir: Some(temp.path().join("config")),
            data_dir: Some(temp.path().join("data")),
            ..Default::default()
        })
        .unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        let config = paths.config.join("config.toml");
        fs::write(&config, "[general]\noffline=true\n[auth.example]\nkind='bearer'\nsecret='env:PERCH_SYNTHETIC_NOT_A_REAL_SECRET'\norigins=['https://example.invalid']\nstore_content=true\n").unwrap();
        let engine = Arc::new(Engine::new(paths, false).unwrap());
        engine.ensure_database().unwrap();
        let mut backend = Backend::new(engine.clone());
        let path = temp.path().join("explicit.gif");
        let old = ImageSave {
            path: path.to_str().unwrap().to_owned(),
            bytes: Arc::from(&b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\x21\xf9\x04\x01\x00\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b"[..]),
            privacy_epoch: engine.privacy_epoch(),
        };
        let marker = Store::restore_marker_path(&engine.paths.db);
        fs::write(&marker, "isolated failure fixture").unwrap();
        fs::write(&config, "[general]\noffline=true\n").unwrap();
        let wait_for = |held| {
            let deadline = Instant::now() + Duration::from_secs(7);
            loop {
                let _ = engine.poll_config();
                if engine.privacy_held() == held {
                    return;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(60));
            }
        };
        wait_for(true);
        assert!(
            matches!(backend.request(Request::SaveImage(old.clone())), Ok(Response::Options(options)) if options.privacy_held)
        );
        assert!(!path.exists());

        fs::remove_file(marker).unwrap();
        wait_for(false);
        backend.request(Request::Poll).unwrap();
        assert_ne!(old.privacy_epoch, engine.privacy_epoch());
        assert!(backend.request(Request::SaveImage(old.clone())).is_err());
        assert!(!path.exists());

        let current = ImageSave {
            privacy_epoch: engine.privacy_epoch(),
            ..old
        };
        assert!(matches!(
            backend.request(Request::SaveImage(current.clone())),
            Ok(Response::Message(_))
        ));
        assert_eq!(fs::read(path).unwrap().as_slice(), current.bytes.as_ref());
    }
}
