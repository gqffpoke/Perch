//! Persistent model. All timestamps are UTC milliseconds; empty folder is unfiled.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A subscription, including per-feed JSON overrides and cache validators.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Feed {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub folder: String,
    pub auth: Option<String>,
    pub paused: bool,
    pub archived: bool,
    pub pinned: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub next_fetch: i64,
    pub last_fetch: Option<i64>,
    pub failures: u32,
    pub settings: serde_json::Value,
    pub tags: Vec<String>,
}

/// A single delivery. Zero IDs on ingestion are populated from database identity.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Entry {
    pub id: i64,
    pub feed_id: i64,
    pub external_id: Option<String>,
    pub title: String,
    pub url: String,
    pub summary: String,
    pub body: String,
    pub author: String,
    pub published: Option<i64>,
    pub attachments: Vec<Attachment>,
}

/// An enclosure reference; storage performs no network requests.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Attachment {
    pub url: String,
    pub mime: String,
    pub size: Option<i64>,
}

/// A logical article with representative or matching entry; sources are feed IDs.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Article {
    pub id: i64,
    pub entry: Entry,
    pub read_at: Option<i64>,
    /// Opaque per-article guard for delayed reads. Never expose it as CLI data
    /// or restore it from an untrusted serialized listing.
    #[serde(skip)]
    pub read_epoch: i64,
    pub starred: bool,
    pub read_later: bool,
    pub hidden: bool,
    pub unconfirmed: bool,
    pub revision: i64,
    pub fetched: i64,
    pub updated: i64,
    pub score: i32,
    pub tags: Vec<String>,
    pub sources: Vec<i64>,
    pub matched: Vec<String>,
}

/// A snapshot query. Limit None means no truncation. Set full to include bodies.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SearchOptions {
    pub search: String,
    pub timezone: String,
    /// Empty or fetched, updated, score, published, title or feed. Entry-specific
    /// fields use the representative entry to keep merged articles contiguous.
    pub sort: String,
    /// Direction of both primary sort key and ID tiebreaker.
    pub ascending: bool,
    pub feed_id: Option<i64>,
    pub folder: Option<String>,
    pub unread: bool,
    pub starred: bool,
    pub read_later: bool,
    pub hidden: bool,
    pub archived: bool,
    pub unconfirmed: bool,
    pub full: bool,
    pub limit: Option<usize>,
    pub before: Option<(i64, i64)>,
    pub now: i64,
    pub saved: HashMap<String, String>,
}

/// Distinct logical IDs affected by a successfully committed batch.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct IngestReport {
    pub new: Vec<i64>,
    pub updated: Vec<i64>,
    pub new_sources: Vec<i64>,
}

/// An attempt summary; use sanitized status and reason codes only.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FetchRecord {
    pub at: i64,
    pub status: String,
    pub elapsed_ms: i64,
    pub bytes: i64,
    pub added: i64,
    pub updated: i64,
    pub reason: String,
}

/// A post-commit notification outcome, not a copy of its body.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Notification {
    pub at: i64,
    pub article_id: i64,
    pub reason: String,
    pub result: String,
}

/// A database summary with logical counts and allocated bytes.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Stats {
    pub articles: i64,
    pub entries: i64,
    pub feeds: i64,
    pub unread: i64,
    pub bytes: i64,
    pub version: i64,
}

/// A manual edit, atomic over all selected IDs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// Set read state, preserving the original read time on repeat.
    Read(bool),
    /// Set starred state.
    Star(bool),
    /// Set the independent read-later flag.
    Later(bool),
    /// Set visibility; this does not change read state.
    Hide(bool),
    /// Hide and mark read atomically, without acknowledging a revision.
    HideRead,
    /// Acknowledge the current revision only.
    Acknowledge,
    /// Mark read and acknowledge the current revision.
    Open,
    /// Force inclusion of a tag.
    AddTag(String),
    /// Exclude a tag, including automatic assignments.
    RemoveTag(String),
    /// Apply a normalized set of tag inclusions and exclusions in one transaction.
    /// If a name appears more than once, the last edit wins.
    PatchTags(Vec<(String, bool)>),
    /// Clear manual overrides; run rules again to recalculate automatic values.
    Reset,
}
/// Distinct unread articles by subscription, folder (including descendants) and smart view.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnreadCounts {
    /// Visible articles in live subscriptions, including read articles.
    pub visible: i64,
    /// Visible counts by subscription.
    pub visible_feeds: std::collections::BTreeMap<i64, i64>,
    /// Distinct visible counts by ancestor path.
    pub visible_folders: std::collections::BTreeMap<String, i64>,
    pub total: i64,
    pub feeds: std::collections::BTreeMap<i64, i64>,
    pub folders: std::collections::BTreeMap<String, i64>,
    pub starred: i64,
    pub read_later: i64,
    pub hidden: i64,
    pub unconfirmed: i64,
    pub archived: i64,
}

/// Preflight of a manual edit, valid for the transaction in which it was computed.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChangePlan {
    /// Distinct live articles targeted by the operation, including no-ops.
    pub selected: usize,
    /// Rows whose state or manual overrides would change.
    pub changed: usize,
    /// Estimated logical history charge, including both directions of the delta.
    pub undo_bytes: u64,
    /// Maximum permitted history charge for a single operation.
    pub undo_limit: u64,
}

impl ChangePlan {
    /// Whether this operation can be logged without exceeding the budget.
    pub const fn fits_undo(&self) -> bool {
        self.undo_bytes <= self.undo_limit
    }
}

/// Opt-in portable profile snapshot data beyond subscriptions, articles and configuration.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProfileBackupOptions<'a> {
    /// Include the local undo/redo, fetch and notification journals.
    pub include_history: bool,
    /// Include an existing allowlisted layout file from the profile's state directory.
    /// Never reads arbitrary files inside the state directory.
    pub ui_state: Option<&'a std::path::Path>,
}
