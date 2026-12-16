use serde::{Deserialize, Serialize};

/// Flags that can be set independently by either the user or automation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flag {
    /// Read/unread, independent of revision acknowledgment.
    Read,
    /// Keep in Starred.
    Starred,
    /// Keep in Read Later.
    ReadLater,
    /// Exclude from default views.
    Hidden,
}

/// Article flags and revision counters. A new article starts unread at revision one.
/// Use a single [ArticleState] for all source entries of a merged article.
///
/// ```
/// use perch_core::{ArticleState, Flag};
/// let mut state = ArticleState::default();
/// state.open(50);
/// state.revise(false);
/// assert!(state.unconfirmed());
/// assert_eq!(state.read_at, Some(50));
/// state.set(Flag::Read, false, 75);
/// assert!(state.unconfirmed());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArticleState {
    /// Milliseconds since epoch, set on unread-to-read only.
    pub read_at: Option<i64>,
    /// Starred, independent of the other flags.
    pub starred: bool,
    /// Kept for later reading.
    pub read_later: bool,
    /// Excluded from default views.
    pub hidden: bool,
    /// Most recent substantive change.
    pub revision: i64,
    /// Last explicitly acknowledged revision.
    pub acknowledged: i64,
}

impl Default for ArticleState {
    fn default() -> Self {
        Self {
            read_at: None,
            starred: false,
            read_later: false,
            hidden: false,
            revision: 1,
            acknowledged: 1,
        }
    }
}

impl ArticleState {
    /// Set exactly one flag. Returns true when the value changed.
    pub fn set(&mut self, flag: Flag, value: bool, now_ms: i64) -> bool {
        match flag {
            Flag::Read => {
                let changed = self.read_at.is_some() != value;
                if changed {
                    self.read_at = value.then_some(now_ms);
                }
                changed
            }
            Flag::Starred => std::mem::replace(&mut self.starred, value) != value,
            Flag::ReadLater => std::mem::replace(&mut self.read_later, value) != value,
            Flag::Hidden => std::mem::replace(&mut self.hidden, value) != value,
        }
    }

    /// Explicit viewing acknowledges the current revision and marks it read.
    pub fn open(&mut self, now_ms: i64) {
        self.set(Flag::Read, true, now_ms);
        self.acknowledge();
    }

    /// Confirm the displayed revision without changing the independent read flag.
    pub fn acknowledge(&mut self) {
        self.acknowledged = self.revision;
    }

    /// Call only on substantive changes, not on extra source deliveries.
    /// A saturated counter still invalidates the old acknowledgment.
    pub fn revise(&mut self, mark_unread: bool) {
        self.revision = self.revision.saturating_add(1);
        self.acknowledged = self.acknowledged.min(self.revision.saturating_sub(1));
        if mark_unread {
            self.read_at = None;
        }
    }

    /// Whether the current revision awaits acknowledgment.
    pub fn unconfirmed(&self) -> bool {
        self.revision > self.acknowledged
    }

    /// Retention eligibility gate, independent of age and source-specific policy.
    /// The caller must separately check the age/size threshold for every source.
    pub fn protected(&self, has_manual_tag: bool) -> bool {
        self.read_at.is_none()
            || self.starred
            || self.read_later
            || self.unconfirmed()
            || has_manual_tag
    }
}
