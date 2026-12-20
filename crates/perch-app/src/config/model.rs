//! Config file data structures; defaults also drive example and schema generation.
use super::{Result, duration_ms, size_bytes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

// Keep the Rust defaults, TOML defaults and schema in a single declaration.
macro_rules! settings {
    ($(#[$meta:meta])* $name:ident { $($(#[$docs:meta])* $field:ident:$ty:ty = $value:expr),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone,Debug,Serialize,Deserialize,JsonSchema)]
        #[serde(default,deny_unknown_fields)]
        pub struct $name { $($(#[$docs])* pub $field:$ty,)* }
        impl Default for $name {
            fn default()->Self { Self { $($field:$value,)* } }
        }
    }
}

settings! {
    /// Effective user settings. Missing entries inherit built-in defaults.
    Config {
        /// Configuration format version. Changes require explicit migration.
        schema_version:u32=1,
        /// Optional base TOML file, resolved relative to this file.
        extends:Option<PathBuf>=None,
        /// Startup and connectivity preferences.
        general:General=General::default(),
        /// Layout and display.
        ui:Ui=Ui::default(),
        /// Full-screen reading.
        reader:Reader=Reader::default(),
        /// Automatic refresh and scheduling.
        refresh:Refresh=Refresh::default(),
        /// HTTP client preferences.
        network:Network=Network::default(),
        /// Named authentication references, never credential values.
        auth:BTreeMap<String,Auth>=BTreeMap::new(),
        /// Retention and article behavior.
        storage:Storage=Storage::default(),
        /// Interactive query preferences.
        search:Search=Search::default(),
        /// Operating-system notifications.
        notifications:Notifications=Notifications::default(),
        /// Automatic backup policy.
        backup:Backup=Backup::default(),
        /// Disposable caches.
        cache:Cache=Cache::default(),
        /// External link opening.
        browser:Browser=Browser::default(),
        /// Other external commands.
        external:External=External::default(),
        /// Local diagnostics.
        logging:Logging=Logging::default(),
        /// Application commands (not shell expressions).
        commands:Commands=Commands::default(),
    }
}
settings! {
    /// Basic application preferences.
    General {
        /// Disable network jobs, including startup requests.
        offline:bool=false,
        /// Save non-sensitive navigation and layout state in the state directory.
        remember_ui:bool=true
    }
}
settings! {
    /// Terminal presentation and control.
    Ui {
        /// Built-in or custom theme name.
        theme:String="terminal".into(),
        /// unicode, ascii, or nerd.
        icons:String="unicode".into(),
        /// Pane arrangement.
        layout:Layout=Layout::default(),
        /// List presentation.
        articles:Articles=Articles::default(),
        /// Navigation tree.
        sidebar:Sidebar=Sidebar::default(),
        /// Absolute times and time zone.
        datetime:DateTime=DateTime::default(),
        /// Terminal pointer input.
        mouse:Mouse=Mouse::default(),
        /// Ask before exiting the main screen.
        confirm_quit:bool=true,
        /// Multi-key shortcut timing.
        keybindings:Keybindings=Keybindings::default(),
        /// Show the status bar.
        status:bool=true,
        /// Show key hints.
        guide:bool=true
    }
}
settings! {
    /// Timing of multi-key shortcuts.
    Keybindings {
        /// Delay before showing possible continuations. Zero shows them immediately.
        guide_delay:String="300ms".into(),
        /// Maximum interval between keys. Zero disables expiration.
        timeout:String="10s".into()
    }
}
settings! {
    /// Pane geometry; percentages apply to available width.
    Layout {
        /// horizontal, stacked, two-pane, or single.
        mode:String="horizontal".into(),
        /// Preferred tree width, in columns or as a percentage.
        sidebar_width:String="20%".into(),
        /// Preferred preview width, in columns or as a percentage.
        preview_width:String="40%".into()
    }
}
settings! {
    /// Article listing options.
    Articles {
        /// compact, comfortable, or expanded.
        density:String="compact".into(),
        /// Maximum feed column width in terminal cells. Zero hides the column.
        feed_max_width:u16=16,
        /// Default sort field.
        sort:String="published".into(),
        /// asc or desc.
        order:String="desc".into(),
        /// Mark an unread article as read after the cursor stays on it. Set false to disable this timer.
        auto_mark_read:bool=true,
        /// Delay from 100ms through 10m inclusive. Use a whole number with ms, s, or m, even when the timer is disabled.
        auto_mark_read_delay:String="3s".into()
    }
}
impl Articles {
    pub(super) fn checked_auto_mark_read_delay(&self) -> Option<Duration> {
        duration_ms(&self.auto_mark_read_delay)
            .ok()
            .and_then(|ms| u64::try_from(ms).ok())
            .filter(|ms| (100..=600_000).contains(ms))
            .map(Duration::from_millis)
    }

    /// Continuous selection time, independent of the enable switch.
    ///
    /// Profile validation rejects invalid values. An unchecked, directly
    /// constructed model falls back to three seconds, never a zero delay.
    ///
    ///     let articles = perch_app::config::Articles::default();
    ///     assert_eq!(articles.auto_mark_read_delay(), std::time::Duration::from_secs(3));
    pub fn auto_mark_read_delay(&self) -> Duration {
        self.checked_auto_mark_read_delay()
            .unwrap_or(Duration::from_secs(3))
    }
}
settings! {
    /// Feed and folder tree.
    Sidebar {
        /// Hide subscriptions with no unread items.
        hide_empty:bool=false
    }
}
settings! {
    /// Display and local-calendar policy.
    DateTime {
        /// local, UTC, or an IANA time zone such as Asia/Tokyo.
        timezone:String="local".into(),
        /// Absolute Chrono format for rows.
        article_list:String="%Y-%m-%d %H:%M".into(),
        /// Absolute Chrono format for detailed dates.
        article_detail:String="%Y-%m-%d %H:%M:%S".into()
    }
}
settings! {
    /// Pointer controls.
    Mouse {
        /// Enable terminal mouse capture.
        enabled:bool=true,
        /// Scroll body rows per notch.
        scroll_lines:u16=3,
        /// Move list items per notch.
        list_scroll_lines:u16=1
    }
}
settings! {
    /// Full-screen reader options.
    Reader {
        /// Manually requested images only.
        images:Images=Images::default(),
        /// Source code blocks.
        code:Code=Code::default()
    }
}
settings! {
    /// Rendering for user-requested images.
    Images {
        /// auto, halfblocks, or sixel.
        protocol:String="auto".into()
    }
}
settings! {
    /// Code block presentation.
    Code {
        /// Highlight code blocks with an explicit language.
        highlight:bool=true
    }
}
settings! {
    /// Request scheduling.
    Refresh {
        /// Update due feeds on startup.
        startup:bool=true,
        /// Duration of at least one minute, or manual.
        interval:String="15m".into(),
        /// Maximum concurrent transfers across hosts.
        concurrency:usize=16,
        /// Maximum concurrent transfers per host.
        per_host:usize=2,
        /// Minimum time between requests to the same host.
        host_interval:String="1s".into(),
        /// Time without articles before warning.
        stale_after:String="30d".into(),
        /// Number of new items in one batch that triggers a surge warning.
        surge_threshold:u32=100
    }
}
impl Refresh {
    /// Milliseconds to the next regular poll; manual schedules have no deadline.
    pub fn interval_ms(&self) -> Option<i64> {
        duration_ms(&self.interval).ok()
    }
}
settings! {
    /// Client policy. Credentials are always provided through a named reference.
    Network {
        /// Connection timeout.
        connect_timeout:String="10s".into(),
        /// Overall request timeout.
        timeout:String="30s".into(),
        /// Maximum number of redirects.
        redirects:u8=5,
        /// Optional non-secret HTTP user agent.
        user_agent:Option<String>=None,
        /// Proxy selection.
        proxy:Proxy=Proxy::default(),
        /// Additional trust material.
        tls:Tls=Tls::default()
    }
}
settings! {
    /// HTTP or SOCKS5 proxy, without inline credentials.
    Proxy {
        /// system, off, or manual.
        mode:String="system".into(),
        /// Proxy URL required for manual mode.
        url:Option<String>=None
    }
}
settings! {
    /// TLS trust settings.
    Tls {
        /// Optional additional PEM-encoded CA certificate file.
        ca_file:Option<PathBuf>=None
    }
}
/// Authentication profile with a strict origin allowlist, never a literal secret.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    /// basic, bearer, header, cookie, cookie-file, or oauth2.
    pub kind: String,
    /// Permitted origins, with no path, query or fragment.
    pub origins: Vec<String>,
    /// Reference: keyring:ID, env:NAME, or file:PATH.
    pub secret: String,
    /// Optional separate secret reference for the full private feed URL.
    pub url_ref: Option<String>,
    /// Header name for a custom header.
    pub header: Option<String>,
    /// User name for HTTP Basic.
    pub username: Option<String>,
    /// Authorization server URL.
    pub authorization_url: Option<String>,
    /// OAuth token exchange endpoint.
    pub token_url: Option<String>,
    /// Device authorization endpoint.
    pub device_url: Option<String>,
    /// Public OAuth client identifier.
    pub client_id: Option<String>,
    /// Authorization Code callback using http://127.0.0.1 and an explicit nonzero port.
    pub redirect_uri: Option<String>,
    /// Requested OAuth permissions.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Allow cleartext persistence of authenticated bodies and summaries.
    #[serde(default)]
    pub store_content: bool,
}
settings! {
    /// Retention and revision handling.
    Storage {
        /// Time since read; unlimited disables age-based expiration.
        retention:String="90d".into(),
        /// Optional per-source cap, subject to protection rules.
        max_entries:Option<u64>=None,
        /// Mark changed articles unread.
        unread_on_update:bool=false
    }
}
settings! {
    /// Interactive searches.
    Search {
        /// Delay before starting a new incremental search.
        debounce:String="200ms".into(),
        /// Maximum number of saved history entries.
        history_limit:usize=100
    }
}
settings! {
    /// Notification policy, off until explicitly enabled.
    Notifications {
        /// Allow notifications for matching articles.
        enabled:bool=false,
        /// Suppress when the terminal has focus.
        suppress_focused:bool=true,
        /// Allow new sources to notify about an existing article.
        allow_duplicates:bool=false,
        /// Allow notifications for auto-read items.
        allow_read:bool=false,
        /// Collect matching items for this period.
        aggregate_window:String="30s".into(),
        /// Maximum number of items per notification.
        aggregate_count:usize=5,
        /// Start of local quiet hours, HH:MM.
        quiet_start:Option<String>=None,
        /// End of local quiet hours, HH:MM; may cross midnight.
        quiet_end:Option<String>=None,
        /// Weekdays on which quiet hours begin (ISO Monday=1 through Sunday=7).
        quiet_days:Vec<u8>=(1..=7).collect()
    }
}
settings! {
    /// Backup retention, excluding manually created and migration copies.
    Backup {
        /// Take daily backups.
        daily:bool=false,
        /// Include local activity history in automatic backups.
        include_history:bool=false,
        /// Include the sanitized UI state in automatic backups when UI persistence is enabled.
        include_ui_state:bool=false,
        /// Maximum number of automatic generations.
        generations:usize=7,
        /// Limit the combined size of automatic backups, or unlimited.
        max_size:String="unlimited".into()
    }
}
settings! {
    /// Transient data.
    Cache {
        /// Total capacity in B, KiB, MiB, or GiB. A zero limit disables caching.
        max_size:String="500MiB".into()
    }
}
impl Cache {
    /// Maximum space for disposable cache entries in bytes. Zero disables caching.
    ///
    /// # Errors
    /// Rejects an invalid unit or overflow in settings constructed directly.
    ///
    ///     assert_eq!(perch_app::config::Cache::default().max_size_bytes().unwrap(), 524_288_000);
    pub fn max_size_bytes(&self) -> Result<u64> {
        size_bytes(&self.max_size)
    }
}
impl Backup {
    /// Combined space allowed for automatic backups, or no limit.
    ///
    /// # Errors
    /// Rejects an invalid unit or overflow in settings constructed directly.
    pub fn max_size_bytes(&self) -> Result<Option<u64>> {
        (self.max_size != "unlimited")
            .then(|| size_bytes(&self.max_size))
            .transpose()
    }
}
impl Search {
    /// Delay before starting an incremental search, in milliseconds.
    ///
    /// # Errors
    /// Rejects an invalid unit, overflow, or a delay outside 150–250 ms.
    pub fn debounce_ms(&self) -> Result<u64> {
        let ms = duration_ms(&self.debounce)?;
        super::ensure(
            (150..=250).contains(&ms),
            "search.debounce must be 150ms to 250ms",
        )?;
        Ok(ms as u64)
    }
}
settings! {
    /// Browser command as an argument vector.
    Browser {
        /// Empty delegates to the OS. Use {url} in a separate argument.
        command:Vec<String>=Vec::new()
    }
}
settings! {
    /// External editor invocation.
    External {
        /// Editor program and arguments, with optional {file} placeholder.
        editor:Vec<String>=Vec::new()
    }
}
settings! {
    /// Application logging; never include bodies, credentials, or queries.
    Logging {
        /// off, error, warn, info, debug, or trace; PERCH_LOG overrides this.
        level:String="warn".into(),
        /// Format local log records as JSON.
        json:bool=false
    }
}
settings! {
    /// Named command definitions.
    Commands {
        /// Command aliases by name.
        aliases:BTreeMap<String,Binding>=BTreeMap::new()
    }
}
/// Key sequences by context and literal key.
pub type Keymap = BTreeMap<String, BTreeMap<String, Binding>>;
/// Single command, command with arguments, or ordered sequence.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Binding {
    /// Command name; unbind removes a default.
    Name(String),
    /// Command plus arguments.
    Command(Command),
    /// Commands to execute in order.
    Sequence(Vec<Command>),
}
/// Application command (never a shell expression).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Command {
    /// Application command name.
    pub command: String,
    /// Literal command arguments.
    #[serde(default)]
    pub args: Vec<String>,
}
/// Virtual feed definition with a stable identifier.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedSearch {
    /// Unique stable name used by search:ID.
    pub id: String,
    /// Label to display.
    pub name: String,
    /// Search expression.
    pub query: String,
    /// Optional single grouping level.
    pub group: Option<String>,
    /// Override the default sort.
    pub sort: Option<String>,
    /// Override the default order.
    pub order: Option<String>,
}
settings! {
    /// Override a built-in color scheme.
    Theme {
        /// Built-in base theme.
        inherits:String="terminal".into(),
        /// Named colors.
        palette:BTreeMap<String,String>=BTreeMap::new(),
        /// Styles by semantic role.
        styles:BTreeMap<String,Style>=BTreeMap::new()
    }
}
settings! {
    /// Semantic style overrides.
    Style {
        /// Foreground palette key or color.
        fg:Option<String>=None,
        /// Background palette key or color.
        bg:Option<String>=None,
        /// Bold text.
        bold:bool=false,
        /// Italic text.
        italic:bool=false,
        /// Underline text.
        underline:bool=false
    }
}
impl Config {
    /// Serialize only settings different from the built-in defaults.
    ///
    /// # Errors
    /// Fails if settings cannot be represented in TOML.
    pub fn diff(&self) -> Result<String> {
        fn trim(v: &mut toml::Value, base: &toml::Value) {
            if let (Some(t), Some(defaults)) = (v.as_table_mut(), base.as_table()) {
                t.retain(|k, v| {
                    if let Some(b) = defaults.get(k) {
                        trim(v, b);
                        if v == b || v.as_table().is_some_and(|t| t.is_empty()) {
                            return false;
                        }
                    }
                    true
                });
            }
        }
        let mut v = toml::Value::try_from(self)?;
        trim(&mut v, &toml::Value::try_from(Self::default())?);
        Ok(toml::to_string_pretty(&v)?)
    }
}
