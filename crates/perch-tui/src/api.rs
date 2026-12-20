//! The UI owns no database or OS handles. Callbacks run on a bounded worker.
//! All absolute times on this boundary are Unix milliseconds.

/// Runtime inputs, updated atomically with [Response::Options].
#[derive(Clone, Debug)]
pub struct Options {
    /// Do not submit commands that mutate the profile.
    pub read_only: bool,
    /// Time before the shortcut guide appears after each partial key.
    pub guide_delay: std::time::Duration,
    /// Maximum time between keys, or zero to wait indefinitely.
    pub key_timeout: std::time::Duration,
    /// Validated list dwell interval, or None when automatic reading is off.
    pub auto_mark_read_delay: Option<std::time::Duration>,
    /// Changes only with the effective dwell policy, including off/on cycles.
    pub auto_mark_read_epoch: u64,
    /// Effective configuration object with ui, reader, ... keys.
    pub config: serde_json::Value,
    /// Object of context names to key/command pairs.
    pub keymap: serde_json::Value,
    /// Effective theme, including palette and styles.
    pub theme: serde_json::Value,
    /// If set, open in recovery mode and show this diagnostic.
    pub recovery: Option<String>,
    /// A stricter privacy policy is pending; no old article state may be shown.
    pub privacy_held: bool,
    /// Monotonic privacy generation; discard old view buffers on any change.
    pub privacy_epoch: u64,
    /// Validated startup state from this profile, if persistence is enabled.
    pub ui_state: Option<serde_json::Value>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            read_only: false,
            guide_delay: std::time::Duration::from_millis(300),
            key_timeout: std::time::Duration::from_secs(10),
            auto_mark_read_delay: Some(std::time::Duration::from_secs(3)),
            auto_mark_read_epoch: 0,
            config: Default::default(),
            keymap: Default::default(),
            theme: Default::default(),
            recovery: None,
            privacy_held: false,
            privacy_epoch: 0,
            ui_state: None,
        }
    }
}

/// Lightweight row; full text is fetched only for the current selection.
#[derive(Clone, Debug, Default)]
pub struct Row {
    /// Stable article identifier.
    pub id: i64,
    /// Article-local version for rejecting stale delayed reads.
    pub read_epoch: i64,
    /// Article headline.
    pub title: String,
    /// Representative feed name.
    pub feed: String,
    /// Representative feed ID.
    pub feed_id: i64,
    /// First seen, in UTC milliseconds.
    pub fetched: i64,
    /// Published time, if present.
    pub published: Option<i64>,
    /// Last substantive edit.
    pub updated: i64,
    /// Whether marked as read.
    pub read: bool,
    /// Whether starred.
    pub starred: bool,
    /// Saved for later.
    pub read_later: bool,
    /// Excluded from normal views.
    pub hidden: bool,
    /// New revision not yet seen.
    pub unconfirmed: bool,
    /// Effective score.
    pub score: i32,
    /// Effective tags.
    pub tags: Vec<String>,
    /// Optional explanation of matching fields.
    pub matched: String,
    /// This frozen position remains visible, but its original article was removed.
    pub removed: bool,
}

/// Sidebar entry. A missing feed ID means a virtual list or a folder.
/// If both query and feed ID are provided, combine both filters.
#[derive(Clone, Debug, Default)]
pub struct Source {
    /// Direct subscriptions and child folders, including archived branches.
    pub folder_counts: (i64, i64),
    /// Feed identifier, or none for virtual views.
    pub feed: Option<i64>,
    /// Search expression for this scope.
    pub query: String,
    /// User-facing caption.
    pub title: String,
    /// Ancestor folders in root-to-leaf order.
    pub path: Vec<String>,
    /// Distinct unread count.
    pub unread: usize,
    /// Visible article count once the background summary is ready.
    pub visible: Option<usize>,
    /// Shown above the rest of the tree.
    pub pinned: bool,
    /// Paused subscription.
    pub paused: bool,
    /// Optional short problem summary.
    pub error: Option<String>,
}

/// Paged result and related metadata at one point in time.
#[derive(Clone, Debug, Default)]
pub struct Page {
    /// Rows requested by offset/limit, in requested order.
    pub rows: Vec<Row>,
    /// Total for this scope (None while counting).
    pub total: Option<usize>,
    /// Session-local token for immutable membership and absolute positions.
    pub snapshot: Option<u64>,
    /// The established rows are a stable prefix, but membership is incomplete.
    /// A building page always has a snapshot token and no total.
    pub building: bool,
    /// Feeds, optional smart feeds, tags and archive. UI adds built-in filters.
    pub sources: Vec<Source>,
    /// Distinct visible articles across live subscriptions.
    pub visible: Option<usize>,
    /// Global unread count.
    pub unread: usize,
    /// Source badges are temporary while the hierarchy's unread counts load.
    pub unread_counts_pending: bool,
    /// Last successful refresh, if known.
    pub last_refresh: Option<i64>,
    /// Next scheduled refresh, if any.
    pub next_refresh: Option<i64>,
}

/// Full preview. Retrieving this value must not mark the article read.
#[derive(Clone, Debug, Default)]
pub struct Article {
    /// Matching row, including display information.
    pub row: Row,
    /// Full text or summary.
    pub body: String,
    /// True if the body is HTML.
    pub html: bool,
    /// Canonical public URL, when available.
    pub url: String,
    /// Author display name.
    pub author: String,
}

/// A range and sparse overrides in immutable snapshot coordinates.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    /// Inclusive zero-based interval. Never enumerate this to represent all.
    pub range: Option<(usize, usize)>,
    /// Individual zero-based positions to add.
    pub include: Vec<usize>,
    /// Individual zero-based positions to leave out.
    pub exclude: Vec<usize>,
    /// Restrict to strictly earlier than (reference article ID, time in millis).
    pub older: Option<(i64, i64)>,
}

/// A read-only preview precedes commit. Only the exact returned token is valid.
#[derive(Clone, Copy, Debug)]
pub enum BulkPhase {
    /// Count actual changes and determine Undo availability.
    Preview,
    /// Commit exactly the previously validated target and policy.
    Commit {
        /// Backend-issued token bound to revision and selection.
        token: u64,
        /// Explicit consent to proceed without Undo.
        allow_no_undo: bool,
    },
}

/// Explicit export of an already displayed image to a new file. The backend
/// must reject stale epochs and serialize export with privacy-policy activation.
#[cfg(feature = "inline-images")]
#[derive(Clone)]
pub struct ImageSave {
    /// Path explicitly entered by the user, never taken from an image URL.
    pub path: String,
    /// Original, size-bounded bytes of a successfully decoded image.
    pub bytes: std::sync::Arc<[u8]>,
    /// Privacy generation in which the bytes were presented.
    pub privacy_epoch: u64,
}

#[cfg(feature = "inline-images")]
impl std::fmt::Debug for ImageSave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageSave").finish_non_exhaustive()
    }
}

/// Blocking backend request. UI dispatches on a worker; writes stay ordered.
#[derive(Clone, Debug)]
pub enum Request {
    /// Fetch one page. Empty query means all visible articles.
    List {
        /// Search expression.
        query: String,
        /// Restrict to subscription.
        feed: Option<i64>,
        /// Zero-based result offset.
        offset: usize,
        /// Maximum number of rows requested.
        limit: usize,
        /// fetched, published, updated, score, title, or feed.
        sort: String,
        /// Descending order.
        descending: bool,
        /// Observe before and throughout database scans. A stale view is no
        /// longer used by the UI even if the scan completes concurrently.
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// True for a debounced search before the user presses Enter.
        incremental: bool,
        /// Continue the current frozen membership, including bulk operations.
        reuse: bool,
    },
    /// Full article by id, with no state changes.
    Article(i64),
    /// Recheck eligibility at the writer. Return [Response::AutoRead] only on
    /// commit or [Response::Idle] if the selection or policy is no longer valid.
    AutoMarkRead {
        /// Stable logical article, never a rank in the displayed page.
        id: i64,
        /// State/content generation that was displayed when timing began.
        read_epoch: i64,
        /// Effective policy generation that authorized this delay.
        policy_epoch: u64,
        /// Effective delay, in milliseconds.
        delay_ms: u64,
        /// This selection's cancellation token; check through the commit boundary.
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    /// Persist image bytes only inside the backend's privacy permission gate.
    #[cfg(feature = "inline-images")]
    SaveImage(ImageSave),
    /// Resolve and act on an immutable ordered selection in the backend.
    Bulk {
        /// Session-local snapshot; zero only for all_read / feed_read.
        snapshot: u64,
        /// Position range and sparse overrides.
        selection: Selection,
        /// Backend operation name; independent of UI aliases.
        operation: String,
        /// Operation-specific value, e.g. a tag or feed ID.
        value: String,
        /// Read-only preview or token-bound commit.
        phase: BulkPhase,
        /// Cooperative cancellation, valid through the atomic commit boundary.
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    /// Action with explicit materialized article IDs, optional current
    /// subscription and a single opaque value. No shell interpretation.
    ///
    /// Names: view (read and acknowledge), read, unread, star, unstar, later, unlater, hide, unhide,
    /// hide_read, confirm, undo, redo, delete, forget, feed_read, all_read,
    /// tag_add/tag_remove (tag), feed_add (URL), feed_edit (name),
    /// feed_discover (URL and profile JSON), feed_move/folder_remove/folder_rename (path), feed_remove, feed_pause,
    /// feed_resume, feed_pin, feed_unpin, feed_info, feed_settings, feed_set (setting=JSON), feed_search
    /// (text), import_preview/import (path), update (current/all/due/force/
    /// retry/cancel), open (article; mark read on browser success), open_url
    /// (public URL), copy (plain text), copy_articles (url/markdown/feed),
    /// image (public URL; return Image), settings, config_set (path=value),
    /// reload, rules, rule_test/rule_apply (rule id, empty=all), diagnostics,
    /// notifications, backups, backup_create, backup_restore, tags, details, focus (true/false),
    /// reset, tag_patch (JSON list of {name,add}), ui_state_save (JSON allowlist),
    /// refresh_rows (current snapshot token; return metadata for these IDs),
    /// browse_cancel (cancel the progressive builder for a decimal token).
    Action {
        /// One of the operation names above.
        name: String,
        /// Explicit IDs for single and multiple selection.
        ids: Vec<i64>,
        /// Subscription context.
        feed: Option<i64>,
        /// Command-dependent argument, never a shell string.
        value: String,
    },
    /// Poll side effects and list builders (more frequently during a build).
    /// A finished builder sends BrowseReady or BrowseFailed for its token.
    Poll,
}

/// Callback result. Return Err(String) for user-facing errors, without secrets.
#[derive(Clone, Debug)]
pub enum Response {
    /// Requested page.
    List(Page),
    /// A dwell write committed. Merge only an authoritative row and badges for
    /// the same frozen snapshot. If no page could be read back, normal Poll
    /// must still see the modification and fetch fresh rows.
    AutoRead(Option<Page>),
    /// Requested article.
    Article(Article),
    /// A transient success message.
    Message(String),
    /// A committed placement. Reveal this feed on the next source refresh.
    FeedPlaced(i64),
    /// The matching frozen prefix has a complete, globally addressable order.
    BrowseReady {
        /// Token from the first page.
        snapshot: u64,
        /// Exact total of the completed snapshot.
        total: usize,
    },
    /// The matching frozen prefix stopped before a total was established.
    BrowseFailed {
        /// Token from the first page.
        snapshot: u64,
        /// Reason, distinguishing interruption from failure.
        error: String,
    },
    /// A panel of diagnostics or command output.
    Panel {
        /// Window caption.
        title: String,
        /// One row per line, plain text.
        lines: Vec<String>,
    },
    /// Discovered URLs with each archived subscription's previous folder.
    FeedChoices(Vec<(String, Option<String>)>),
    /// Read-only computation so the user can confirm the exact mutation.
    BulkPreview {
        /// Validity is bound to operation, revision and target in the backend.
        token: u64,
        /// Number of rows that would actually change.
        count: usize,
        /// True when the operation fits the history budget.
        undoable: bool,
        /// Human-readable preview without private material.
        summary: String,
    },
    /// A committed change, preserving the visible view until reload.
    Changed,
    /// Whether a refresh is currently running, including detached workers.
    UpdateRunning(bool),
    /// No new work.
    Idle,
    /// Validated settings from a hot reload.
    Options(Options),
    /// Explicitly fetched image bytes, capped at 10 MiB.
    Image(Vec<u8>),
}
