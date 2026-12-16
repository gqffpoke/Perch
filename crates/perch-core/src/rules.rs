//! Ordered automation with a single, immutable predicate snapshot per article.
use std::collections::{BTreeMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{Clock, Document, ParseError, Query, normalize, search::Candidate};

/// Event that caused a rule evaluation. Names use snake_case on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// First delivery of a logical article.
    NewArticle,
    /// A substantive revision.
    ArticleUpdated,
    /// Additional delivery of an existing article.
    NewSource,
    /// Explicit preview or reapplication. Never sends notifications.
    Manual,
}

/// Declarative, non-executable actions. The last action on each field wins,
/// except that notification suppression cannot be undone by a later request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Mark as read without acknowledging revisions.
    MarkRead,
    /// Restore unread status.
    MarkUnread,
    /// Star the article.
    Star,
    /// Remove a star.
    Unstar,
    /// Save for later.
    ReadLater,
    /// Remove from the reading queue.
    RemoveReadLater,
    /// Hide from normal views.
    Hide,
    /// Show in normal views.
    Unhide,
    /// Assign an automatic tag.
    AddTag {
        /// Nonempty tag label.
        tag: String,
    },
    /// Remove matching automatic tags.
    RemoveTag {
        /// Tag label compared after normalization.
        tag: String,
    },
    /// Add a signed contribution once per matching logical article.
    AddScore {
        /// Amount added before final range validation.
        value: i32,
    },
    /// Request a post-commit notification.
    Notify,
    /// Block all notifications for this evaluation.
    SuppressNotification,
    /// End the current and all subsequent rules immediately.
    StopProcessing,
}

fn enabled() -> bool {
    true
}
fn triggers() -> Vec<Trigger> {
    vec![
        Trigger::NewArticle,
        Trigger::ArticleUpdated,
        Trigger::NewSource,
        Trigger::Manual,
    ]
}

/// One ordered rule. Absence of `enabled` and `on` means enabled for all triggers.
/// Conditions are validated at [RuleSet::compile] time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Stable identifier, unique even among disabled rules.
    pub id: String,
    /// Label used by the editor and change previews.
    pub name: String,
    /// Whether this rule participates in evaluations.
    #[serde(default = "enabled")]
    pub enabled: bool,
    /// Search expression without saved-search references.
    pub condition: String,
    /// Events that may run this rule.
    #[serde(default = "triggers")]
    pub on: Vec<Trigger>,
    /// Actions performed in source order.
    pub actions: Vec<Action>,
}

/// Explicit manual overrides. Remove an option or map entry to restore automatic
/// management; `Some(false)` is a negative override, not a missing value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manual {
    /// Pin read/unread status.
    pub read: Option<bool>,
    /// Pin star status.
    pub starred: Option<bool>,
    /// Pin reading queue membership.
    pub read_later: Option<bool>,
    /// Pin hidden status.
    pub hidden: Option<bool>,
    /// Manually included (true) and excluded (false) labels.
    pub tags: BTreeMap<String, bool>,
}

/// Explanation of a matching rule without storing article text or the query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reason {
    /// Stable rule identifier.
    pub rule_id: String,
    /// Index of the first matching delivery in the input slice.
    pub source_index: usize,
    /// Actions actually reached, including an early stop.
    pub actions: Vec<Action>,
}

/// Effective state, not an increment to apply to an earlier score. The same
/// evaluation is used for preview and for atomic application by storage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    /// Read status. Storage preserves the timestamp if already read.
    pub read: bool,
    /// Star status after manual overrides.
    pub starred: bool,
    /// Reading queue membership.
    pub read_later: bool,
    /// Hidden status.
    pub hidden: bool,
    /// Effective score, including the maximum of the raw source scores.
    pub score: i32,
    /// Final labels, deduplicated by normalized spelling.
    pub tags: Vec<String>,
    /// Matched identifiers in definition order.
    pub matched: Vec<String>,
    /// Delivery and actions for each match.
    pub reasons: Vec<Reason>,
    /// One or more rules requested notification.
    pub notify: bool,
    /// Suppression by rule, manual evaluation or effective hidden state.
    /// Additional external policy (first fetch, quiet hours) belongs to the caller.
    pub suppressed: bool,
}

/// Rule errors are safe to display without logging expressions or article content.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RuleError {
    /// A rule definition has invalid metadata or impossible actions.
    #[error("rule {number}: {message}")]
    Invalid {
        /// One-based position in the ordered rule list.
        number: usize,
        /// Non-sensitive explanation.
        message: &'static str,
    },
    /// A condition did not parse.
    #[error("rule {number}: {source}")]
    Condition {
        /// One-based position in the ordered rule list.
        number: usize,
        /// Error relative to the condition.
        source: ParseError,
    },
    /// Evaluation requires at least one source.
    #[error("article has no deliveries")]
    NoSource,
    /// The resulting score does not fit the database model.
    #[error("rule score is outside the signed 32-bit range")]
    Overflow,
}

/// A validated, immutable set of rules. Compile once per configuration reload.
///
/// ```
/// use perch_core::{Document, RuleSet, Manual, Trigger};
/// let rules = RuleSet::compile(&[])?;
/// let docs = [Document { score: 7, ..Document::default() }];
/// let effects = rules.evaluate(&docs, &Manual::default(), Trigger::Manual, 0)?;
/// assert_eq!(effects.score, 7);
/// assert!(effects.suppressed);
/// # Ok::<(), perch_core::RuleError>(())
/// ```
#[derive(Debug, Default, Clone)]
pub struct RuleSet(Vec<(Rule, Query)>);

impl RuleSet {
    /// Compile enabled and disabled definitions, keeping their order.
    ///
    /// # Errors
    /// Reports invalid or duplicate metadata, empty actions and invalid conditions.
    pub fn compile(rules: &[Rule]) -> Result<Self, RuleError> {
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        for (index, rule) in rules.iter().enumerate() {
            let number = index + 1;
            let invalid = |message| RuleError::Invalid { number, message };
            if rule.id.trim().is_empty() || rule.name.trim().is_empty() || rule.id.trim() != rule.id
            {
                return Err(invalid("invalid identifier or empty name"));
            }
            if !seen.insert(&rule.id) {
                return Err(invalid("duplicate identifier"));
            }
            if rule.on.is_empty() || rule.condition.trim().is_empty() || rule.actions.is_empty() {
                return Err(invalid("events, condition and actions are required"));
            }
            if rule.actions.iter().any(|action| {
                matches!(action,
                Action::AddTag {tag} | Action::RemoveTag {tag} if tag.trim().is_empty())
            }) {
                return Err(invalid("empty tag"));
            }
            let query = Query::parse(&rule.condition)
                .map_err(|source| RuleError::Condition { number, source })?;
            if rule.enabled {
                result.push((rule.clone(), query));
            }
        }
        Ok(Self(result))
    }

    /// Compute all effects locally; no external action is taken. Each document
    /// carries its raw feed score, not the previous automatic article score.
    ///
    /// # Errors
    /// Fails without a source or if the resulting score is outside the i32 range.
    pub fn evaluate(
        &self,
        docs: &[Document],
        manual: &Manual,
        trigger: Trigger,
        now_ms: i64,
    ) -> Result<Effects, RuleError> {
        self.evaluate_at(docs, manual, trigger, &Clock::local(now_ms))
    }

    /// Like [Self::evaluate], with a fixed time zone for all relative filters.
    ///
    /// # Errors
    /// Returns [RuleError::NoSource] or [RuleError::Overflow].
    pub fn evaluate_at(
        &self,
        docs: &[Document],
        manual: &Manual,
        trigger: Trigger,
        clock: &Clock,
    ) -> Result<Effects, RuleError> {
        let first = docs.first().ok_or(RuleError::NoSource)?;
        let score = docs
            .iter()
            .map(|d| d.score)
            .max()
            .ok_or(RuleError::NoSource)?;
        // Never feed back previous automatic labels, Hidden or score increments.
        // Sticky read/star/later values persist when no longer matched.
        let base = Document {
            read_at: match manual.read {
                Some(false) => None,
                Some(true) => Some(first.read_at.unwrap_or(clock.now_ms())),
                None => first.read_at,
            },
            starred: manual.starred.unwrap_or(first.starred),
            read_later: manual.read_later.unwrap_or(first.read_later),
            hidden: manual.hidden.unwrap_or(false),
            unconfirmed: first.unconfirmed,
            tags: manual
                .tags
                .iter()
                .filter(|(_, on)| **on)
                .map(|(tag, _)| tag.clone())
                .collect(),
            score,
            ..Document::default()
        };
        let candidates: Vec<_> = docs.iter().map(|doc| Candidate::new(doc, &base)).collect();
        let mut score = i64::from(base.score);
        let mut result = Effects {
            read: base.read_at.is_some(),
            starred: base.starred,
            read_later: base.read_later,
            suppressed: trigger == Trigger::Manual,
            ..Effects::default()
        };
        let mut tags = BTreeMap::new();
        'rules: for (rule, condition) in &self.0 {
            if !rule.on.contains(&trigger) {
                continue;
            }
            let Some(source_index) = candidates
                .iter()
                .position(|candidate| condition.test(candidate, *clock))
            else {
                continue;
            };
            result.matched.push(rule.id.clone());
            let mut reason = Reason {
                rule_id: rule.id.clone(),
                source_index,
                actions: Vec::new(),
            };
            for action in &rule.actions {
                reason.actions.push(action.clone());
                match action {
                    Action::MarkRead => result.read = true,
                    Action::MarkUnread => result.read = false,
                    Action::Star => result.starred = true,
                    Action::Unstar => result.starred = false,
                    Action::ReadLater => result.read_later = true,
                    Action::RemoveReadLater => result.read_later = false,
                    Action::Hide => result.hidden = true,
                    Action::Unhide => result.hidden = false,
                    Action::AddTag { tag } => {
                        tags.insert(normalize(tag), tag.clone());
                    }
                    Action::RemoveTag { tag } => {
                        tags.remove(&normalize(tag));
                    }
                    Action::AddScore { value } => {
                        score = score
                            .checked_add(i64::from(*value))
                            .ok_or(RuleError::Overflow)?;
                    }
                    Action::Notify => result.notify = true,
                    Action::SuppressNotification => result.suppressed = true,
                    Action::StopProcessing => {
                        result.reasons.push(reason);
                        break 'rules;
                    }
                }
            }
            result.reasons.push(reason);
        }
        result.score = i32::try_from(score).map_err(|_| RuleError::Overflow)?;
        result.read = manual.read.unwrap_or(result.read);
        result.starred = manual.starred.unwrap_or(result.starred);
        result.read_later = manual.read_later.unwrap_or(result.read_later);
        result.hidden = manual.hidden.unwrap_or(result.hidden);
        result.suppressed |= result.hidden;
        for (tag, include) in &manual.tags {
            if *include {
                tags.insert(normalize(tag), tag.clone());
            } else {
                tags.remove(&normalize(tag));
            }
        }
        result.tags = tags.into_values().collect();
        Ok(result)
    }
}
