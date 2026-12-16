//! Pure domain logic for Perch. No network, database, process or filesystem access.
//!
//! An article can have several deliveries. Evaluate an entire query against each
//! delivery **before** merging results by article id, never against a union of fields.
//!
//! ```
//! use perch_core::{Document, Query};
//! let source = Document { title: "Ｃ＃入門".into(), ..Document::default() };
//! let search = Query::parse("title:C# 入門 is:unread")?;
//! assert!(search.visible(&source, 0));
//! # Ok::<(), perch_core::ParseError>(())
//! ```

mod identity;
mod rules;
mod search;
mod state;

pub use identity::{
    ArticleId, EntryId, FeedId, FolderId, canonical_url, normalize, subscription_url,
};
pub use rules::{Action, Effects, Manual, Reason, Rule, RuleError, RuleSet, Trigger};
pub use search::{
    Clock, DisplayField, DisplayMatches, DisplayRanges, Document, ParseError, Query, completions,
};
pub use state::{ArticleState, Flag};
