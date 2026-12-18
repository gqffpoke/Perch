use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(name = "perch", version, about = "A keyboard-first RSS reader")]
pub struct Cli {
    #[arg(long, global = true)]
    pub profile: Option<String>,
    #[arg(long, global = true)]
    pub config_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    pub portable: bool,
    #[arg(long, global = true)]
    pub read_only: bool,
    #[arg(long, global = true)]
    pub non_interactive: bool,
    #[arg(long, global = true, value_enum, default_value = "table")]
    pub format: Format,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
pub enum Format {
    #[default]
    Table,
    Plain,
    Json,
    Jsonl,
    Csv,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the terminal reader (default).
    Tui,
    /// Manage feeds and folders.
    #[command(subcommand)]
    Feed(FeedCmd),
    /// View and change article state.
    #[command(subcommand)]
    Article(ArticleCmd),
    /// Search using the Perch expression language.
    Search(SearchArgs),
    /// Count unread articles.
    Unread,
    /// Fetch eligible subscriptions.
    Update(UpdateArgs),
    /// Inspect or cancel background jobs in a running profile.
    #[command(subcommand)]
    Job(JobCmd),
    /// Import or preview an OPML subscription file.
    Import(ImportArgs),
    /// Export subscriptions to OPML (standard output if no path).
    Export { path: Option<PathBuf> },
    /// Inspect or apply configured rules.
    #[command(subcommand)]
    Rule(RuleCmd),
    /// Manage profile configuration.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Snapshot and restore a profile.
    #[command(subcommand)]
    Backup(BackupCmd),
    /// Check or maintain the database.
    #[command(subcommand)]
    Database(DatabaseCmd),
    /// Diagnose the current profile and build.
    Doctor,
    /// Generate shell completions on standard output.
    Completions {
        #[arg(value_enum, default_value = "powershell")]
        shell: clap_complete::Shell,
    },
}

#[derive(Debug, Subcommand)]
pub enum FeedCmd {
    Add {
        url: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        folder: Option<String>,
        #[arg(long)]
        auth: Option<String>,
        /// Add without contacting the network.
        #[arg(long)]
        offline: bool,
        /// Select a discovered HTML feed instead of the submitted URL.
        #[arg(long)]
        candidate: Option<usize>,
        // The TUI already displayed this destination before placement.
        #[arg(skip)]
        expected_candidate: Option<String>,
    },
    List {
        #[arg(long)]
        archived: bool,
    },
    Show {
        id: i64,
        #[arg(long)]
        history: bool,
    },
    Edit {
        id: i64,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        folder: Option<String>,
        #[arg(long)]
        pinned: Option<bool>,
        #[arg(long)]
        auth: Option<String>,
        /// Set overrides (KEY=JSON) or restore inheritance (KEY=inherit).
        #[arg(long = "setting")]
        settings: Vec<String>,
    },
    Remove {
        id: i64,
        #[arg(long)]
        permanent: bool,
        #[arg(long)]
        yes: bool,
    },
    /// Apply the latest verified permanent redirect for an unauthenticated feed.
    ApplyMove {
        id: i64,
    },
    /// Authorize an OAuth profile and save tokens to the OS keyring.
    Authenticate {
        id: String,
        #[arg(long)]
        device: bool,
    },
    Pause {
        id: i64,
    },
    Resume {
        id: i64,
    },
    Folder {
        #[command(subcommand)]
        command: FolderCmd,
    },
}

#[derive(Debug, Subcommand)]
pub enum FolderCmd {
    List,
    Rename {
        path: String,
        new_path: String,
    },
    Remove {
        path: String,
        #[arg(long)]
        unfile: bool,
    },
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    #[arg(default_value = "")]
    pub expression: String,
    #[arg(long)]
    pub feed: Option<i64>,
    #[arg(long)]
    pub folder: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
    #[arg(long)]
    pub unread: bool,
    #[arg(long)]
    pub count: bool,
}

#[derive(Debug, Subcommand)]
pub enum ArticleCmd {
    List(SearchArgs),
    /// Apply or preview a batch atomically; opt out of Undo only with explicit consent.
    Batch(BatchArgs),
    Show {
        id: i64,
        #[arg(long)]
        mark_read: bool,
        #[arg(long)]
        sources: bool,
    },
    Read(Ids),
    Unread(Ids),
    Star(Flag),
    Hide(Flag),
    Later(Flag),
    Acknowledge(Ids),
    Tag {
        tag: String,
        #[arg(required = true)]
        ids: Vec<i64>,
        #[arg(long)]
        remove: bool,
    },
    Delete {
        #[arg(required = true)]
        ids: Vec<i64>,
        #[arg(long)]
        forget: bool,
        #[arg(long)]
        yes: bool,
    },
    Undo,
    Redo,
    Source {
        entry_id: i64,
        #[arg(long)]
        separate: bool,
    },
}

#[derive(Debug, Args)]
pub struct Ids {
    #[arg(required = true)]
    pub ids: Vec<i64>,
}

#[derive(Debug, Args)]
pub struct Flag {
    #[arg(required = true)]
    pub ids: Vec<i64>,
    #[arg(long)]
    pub off: bool,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Queue a cancellable job in the running reader and return its ID.
    #[arg(long)]
    pub background: bool,
    #[arg(long, conflicts_with = "feed")]
    pub all: bool,
    #[arg(long)]
    pub feed: Option<i64>,
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Subcommand)]
pub enum JobCmd {
    /// List active and recently completed jobs.
    List,
    /// Show the job phase and completed work units.
    Status { id: u64 },
    /// Return the finished job's original output and exit code.
    Result { id: u64 },
    /// Request cooperative cancellation.
    Cancel { id: u64 },
    /// Submit a supported operation to the running reader.
    Start {
        #[command(subcommand)]
        command: BackgroundCmd,
    },
}

#[derive(Debug, Subcommand)]
pub enum BackgroundCmd {
    /// Import a local OPML file; feeds are added individually and never fetched here.
    Import(ImportArgs),
    /// Write an online backup without overwriting an existing file.
    Backup {
        path: Option<PathBuf>,
        #[arg(long)]
        include_history: bool,
        #[arg(long)]
        include_ui_state: bool,
    },
    /// Reapply configured rules in a cancellable atomic transaction.
    RuleApply {
        #[arg(long = "article")]
        articles: Vec<i64>,
        #[arg(long)]
        yes: bool,
    },
    /// Search or count matches; a result listing requires a limit of 1–256 rows.
    Search(SearchArgs),
    /// Check database integrity without editing the database.
    Integrity,
}

impl BackgroundCmd {
    pub fn resolve_external_paths(&mut self, cwd: &std::path::Path) {
        if let Self::Import(ImportArgs { path, .. })
        | Self::Backup {
            path: Some(path), ..
        } = self
            && path.is_relative()
        {
            *path = cwd.join(&*path);
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Import(_) => "import",
            Self::Backup { .. } => "backup",
            Self::RuleApply { .. } => "rule_apply",
            Self::Search(_) => "search",
            Self::Integrity => "integrity",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum BatchKind {
    Read,
    Unread,
    Star,
    Unstar,
    Later,
    Unlater,
    Hide,
    Unhide,
    HideRead,
}

#[derive(Debug, Args)]
pub struct BatchArgs {
    #[arg(value_enum)]
    pub kind: BatchKind,
    #[arg(required = true)]
    pub ids: Vec<i64>,
    #[arg(long, conflicts_with = "without_undo")]
    pub dry_run: bool,
    #[arg(long, requires = "yes")]
    pub without_undo: bool,
    #[arg(long)]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    pub path: PathBuf,
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Subcommand)]
pub enum RuleCmd {
    List,
    Test {
        #[arg(long = "article")]
        articles: Vec<i64>,
    },
    Apply {
        #[arg(long = "article")]
        articles: Vec<i64>,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    Init {
        #[arg(long)]
        full: bool,
    },
    Show {
        #[arg(long, conflicts_with_all=["defaults","diff"])]
        effective: bool,
        #[arg(long, conflicts_with = "diff")]
        defaults: bool,
        #[arg(long)]
        diff: bool,
    },
    Edit {
        #[arg(value_enum, default_value = "config")]
        file: ConfigFile,
    },
    Validate,
    Schema,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ConfigFile {
    Config,
    Keymap,
    Rules,
    Searches,
}

impl ConfigFile {
    pub fn name(self) -> &'static str {
        match self {
            Self::Config => "config.toml",
            Self::Keymap => "keymap.toml",
            Self::Rules => "rules.toml",
            Self::Searches => "searches.toml",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum BackupCmd {
    Create {
        path: Option<PathBuf>,
        /// Include download and notification history, excluding private content.
        #[arg(long)]
        include_history: bool,
        /// Include the profile's remembered, sanitized view state.
        #[arg(long)]
        include_ui_state: bool,
    },
    List,
    Restore {
        path: PathBuf,
        #[arg(long)]
        yes: bool,
        /// Also restore the optional remembered view state.
        #[arg(long)]
        restore_ui_state: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum DatabaseCmd {
    Check,
    Optimize,
    RebuildSearch,
    /// Recheck a read-only profile and resume after freeing space.
    Resume,
    Stats,
}

impl Command {
    pub fn changes_profile(&self) -> bool {
        match self {
            Self::Tui
            | Self::Unread
            | Self::Search(_)
            | Self::Job(_)
            | Self::Doctor
            | Self::Export { .. }
            | Self::Completions { .. } => false,
            Self::Feed(
                FeedCmd::List { .. }
                | FeedCmd::Show { .. }
                | FeedCmd::Folder {
                    command: FolderCmd::List,
                },
            ) => false,
            Self::Article(
                ArticleCmd::List(_)
                | ArticleCmd::Show {
                    mark_read: false, ..
                },
            ) => false,
            Self::Rule(RuleCmd::List | RuleCmd::Test { .. }) => false,
            Self::Article(ArticleCmd::Batch(args)) if args.dry_run => false,
            Self::Config(ConfigCmd::Show { .. } | ConfigCmd::Validate | ConfigCmd::Schema) => false,
            Self::Backup(BackupCmd::List) => false,
            Self::Database(DatabaseCmd::Check | DatabaseCmd::Stats) => false,
            Self::Import(args) if args.dry_run => false,
            _ => true,
        }
    }

    pub fn requires_exclusive(&self) -> bool {
        matches!(
            self,
            Self::Backup(BackupCmd::Restore { .. })
                | Self::Database(DatabaseCmd::Optimize | DatabaseCmd::RebuildSearch)
        )
    }

    pub fn resolve_external_paths(&mut self, cwd: &std::path::Path) {
        let resolve = |path: &mut PathBuf| {
            if path.is_relative() {
                *path = cwd.join(&*path);
            }
        };
        match self {
            Self::Import(args) => resolve(&mut args.path),
            Self::Export { path: Some(path) }
            | Self::Backup(
                BackupCmd::Create {
                    path: Some(path), ..
                }
                | BackupCmd::Restore { path, .. },
            ) => resolve(path),
            _ => {}
        }
    }
    pub fn independent_of_database(&self) -> bool {
        matches!(
            self,
            Self::Config(_)
                | Self::Feed(FeedCmd::Authenticate { .. })
                | Self::Completions { .. }
                | Self::Doctor
                | Self::Backup(BackupCmd::List)
        )
    }
}
