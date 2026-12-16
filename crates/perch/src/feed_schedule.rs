//! Persist request facts, not an effective interval. Every automatic deadline
//! is a projection over the latest policy and those facts.

use perch_app::{
    config::ConfigSet,
    refresh::{self, NEVER, Outcome},
};
use perch_storage::Feed;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::feed_validation;

const MEMORY: &str = "refresh_memory";
pub(super) const LEGACY: &str = "legacy_safe_until";
pub(super) const RETRY: &str = "retry_not_before";
pub(super) const REASON: &str = "schedule_reason";
pub(super) const STARTUP: &str = "startup_not_before";
pub(super) const POLICY: &str = "transport_policy";

/// Fingerprint only configured settings and credential *references*, never
/// credentials or resolved URLs. Runtime results are only committed under the
/// transport configuration that produced them. The durable stamp also scopes
/// validators after a configuration edit made while the reader was stopped.
pub(super) fn transport_policy(config: &ConfigSet, feed: &Feed) -> blake3::Hash {
    let profile = feed
        .auth
        .as_ref()
        .and_then(|name| config.config.auth.get(name));
    let config_bytes = serde_json::to_vec(&(
        &config.config.network,
        &feed.auth,
        perch_core::subscription_url(&feed.url),
        profile,
        feed.settings.get("encoding"),
        feed.settings.get("proxy"),
        feed.settings.get("untrusted"),
    ))
    .expect("transport policy consists only of serializable configuration");
    blake3::hash(&config_bytes)
}

pub(super) fn uses_private_url(config: &ConfigSet, feed: &Feed) -> bool {
    feed.auth
        .as_ref()
        .and_then(|id| config.config.auth.get(id))
        .is_some_and(|auth| auth.url_ref.is_some())
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ResultKind {
    Success,
    Transient,
    Auth,
    Inaccessible,
    Gone,
}

impl ResultKind {
    fn outcome(self) -> Outcome {
        match self {
            Self::Success => Outcome::Success,
            Self::Transient => Outcome::Transient,
            Self::Auth => Outcome::Auth,
            Self::Inaccessible => Outcome::Inaccessible,
            Self::Gone => Outcome::Gone,
        }
    }
}

impl From<Outcome> for ResultKind {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Success => Self::Success,
            Outcome::Transient => Self::Transient,
            Outcome::Auth => Self::Auth,
            Outcome::Inaccessible => Self::Inaccessible,
            Outcome::Gone => Self::Gone,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct History {
    attempted_at: i64,
    outcome: ResultKind,
    http_until: Option<i64>,
    rss_ttl_s: Option<u64>,
}

fn history(feed: &Feed) -> Option<History> {
    serde_json::from_value(feed.settings.get(MEMORY)?.clone()).ok()
}

fn after_seconds(at: i64, delay: u64) -> i64 {
    at.saturating_add(i64::try_from(delay.saturating_mul(1_000)).unwrap_or(i64::MAX))
}

pub(super) fn retry_deadline(feed: &Feed) -> i64 {
    feed.settings
        .get(RETRY)
        .and_then(Value::as_i64)
        .unwrap_or(i64::MIN)
}

/// The attempt time is when the response/error was observed, not when a slow
/// request began. A failed/conditional response without new freshness facts
/// cannot discard a still-valid hint. An actual body can replace its RSS hints.
pub(super) fn record(
    feed: &mut Feed,
    at: i64,
    outcome: Outcome,
    http_fresh_s: Option<u64>,
    body_ttl_s: Option<Option<u64>>,
    retry_s: Option<u64>,
) {
    let prior = history(feed);
    let previous_http = prior
        .and_then(|h| h.http_until)
        .filter(|deadline| *deadline > at);
    let http_until = if matches!(outcome, Outcome::Success) {
        if let Some(seconds) = http_fresh_s {
            Some(after_seconds(at, seconds))
        } else if body_ttl_s.is_some() {
            None
        } else {
            previous_http
        }
    } else {
        // Cache directives on an error apply to that response, not the
        // previously validated feed.
        previous_http
    };
    let rss_ttl_s = body_ttl_s.unwrap_or_else(|| prior.and_then(|h| h.rss_ttl_s));
    if !feed.settings.is_object() {
        feed.settings = json!({});
    }
    feed.settings[MEMORY] = json!(History {
        attempted_at: at,
        outcome: outcome.into(),
        http_until,
        rss_ttl_s
    });
    if let Some(seconds) = retry_s {
        let floor = retry_deadline(feed).max(after_seconds(at, seconds));
        feed.settings[RETRY] = json!(floor);
    } else if retry_deadline(feed) <= at {
        feed.settings
            .as_object_mut()
            .expect("setting object")
            .remove(RETRY);
    }
    let map = feed.settings.as_object_mut().expect("setting object");
    map.remove(STARTUP);
    map.remove(LEGACY);
}

pub(super) fn same_origin(from: &str, to: &str) -> bool {
    url::Url::parse(from)
        .ok()
        .zip(url::Url::parse(to).ok())
        .is_some_and(|(from, to)| from.origin() == to.origin())
}

pub(super) fn transport_changed(before: &Feed, live: &Feed) -> bool {
    before.url != live.url
        || before.auth != live.auth
        || live.archived
        || ["encoding", "proxy", "untrusted", "transport_generation"]
            .into_iter()
            .any(|key| before.settings.get(key) != live.settings.get(key))
}

/// Changing a subscription's network identity invalidates endpoint facts, not
/// its user-owned settings. Explicit resume allows a retired endpoint again.
pub(super) fn reset_endpoint(feed: &mut Feed) {
    feed.etag = None;
    feed.last_modified = None;
    feed.last_fetch = None;
    feed.failures = 0;
    feed.next_fetch = 0;
    if let Some(map) = feed.settings.as_object_mut() {
        for key in [
            MEMORY,
            RETRY,
            STARTUP,
            LEGACY,
            POLICY,
            "rss_skip_hours",
            "rss_skip_days",
            "pending_move",
            "last_new_article_at",
        ] {
            map.remove(key);
        }
    }
}

pub(super) fn resume(feed: &mut Feed) {
    if history(feed).is_some_and(|h| h.outcome == ResultKind::Gone) {
        feed.settings
            .as_object_mut()
            .expect("recorded object")
            .remove(MEMORY);
        feed.next_fetch = 0;
    }
    feed.paused = false;
    feed.archived = false;
}

pub(super) struct Decision {
    pub(super) at: i64,
    pub(super) reason: &'static str,
}

fn never(reason: &'static str) -> Decision {
    Decision { at: NEVER, reason }
}

pub(super) fn decision(feed: &Feed, settings: &ConfigSet, now: i64) -> Decision {
    if feed.archived {
        return never("archived");
    }
    if feed.paused {
        return never("paused");
    }
    let Some(interval) = feed_validation::interval(feed, settings) else {
        return never("manual interval");
    };

    let basis = history(feed);
    let (mut at, mut reason) = if let Some(h) = basis {
        let regular = refresh::next_deadline(
            h.attempted_at,
            Some(interval),
            Outcome::Success,
            0,
            None,
            feed.id,
        );
        let committed = refresh::next_deadline(
            h.attempted_at,
            Some(interval),
            h.outcome.outcome(),
            feed.failures,
            None,
            feed.id,
        );
        let reason = if committed > regular {
            match h.outcome {
                ResultKind::Auth => "authentication retry floor",
                ResultKind::Inaccessible => "inaccessible endpoint retry floor",
                ResultKind::Gone => "retired endpoint",
                _ => "failure backoff",
            }
        } else {
            "configured interval"
        };
        (committed, reason)
    } else if let Some(last) = feed.last_fetch {
        // Older versions did not preserve the facts that produced a deadline.
        // Keep that known finite deadline at least until a new attempt records
        // its facts; doing otherwise could breach HTTP/RSS constraints.
        let regular =
            refresh::next_deadline(last, Some(interval), Outcome::Success, 0, None, feed.id);
        if feed.next_fetch != NEVER && feed.next_fetch > regular {
            (feed.next_fetch, "previous safe deadline (legacy record)")
        } else {
            (regular, "configured interval")
        }
    } else if feed.failures > 0 && feed.next_fetch != NEVER && feed.next_fetch > 0 {
        (feed.next_fetch, "previous retry deadline (legacy record)")
    } else {
        // Zero means ready and bypasses a needless write on every restart.
        (feed.next_fetch.max(0).min(now), "initial update due")
    };

    let mut apply = |candidate, explanation| {
        if candidate > at {
            at = candidate;
            reason = explanation;
        }
    };
    if let Some(h) = basis {
        if let Some(until) = h.http_until {
            apply(until, "HTTP cache freshness");
        }
        if let Some(ttl) = h.rss_ttl_s {
            // A successful conditional update revalidates the syndication TTL.
            // An error does not renew it.
            if let Some(last) = feed.last_fetch {
                apply(after_seconds(last, ttl), "RSS time to live (TTL)");
            }
        }
    }
    let retry = retry_deadline(feed);
    if retry != i64::MIN {
        apply(retry, "server Retry-After");
    }
    if let Some(legacy) = feed.settings.get(LEGACY).and_then(Value::as_i64) {
        apply(legacy, "previous safe deadline (legacy record)");
    }
    if let Some(startup) = feed.settings.get(STARTUP).and_then(Value::as_i64) {
        apply(startup, "startup refresh disabled");
    }
    let hours = feed
        .settings
        .get("rss_skip_hours")
        .and_then(|v| serde_json::from_value::<Vec<u8>>(v.clone()).ok())
        .unwrap_or_default();
    let days = feed
        .settings
        .get("rss_skip_days")
        .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
        .unwrap_or_default();
    let first_allowed = perch_fetch::next_allowed_time(at, &hours, &days);
    // A suspended machine or a long request queue can miss an allowed
    // deadline and resume inside a blocked interval. Do not turn every
    // overdue result into a new deadline if the current instant is allowed.
    let allowed = if first_allowed <= now {
        let now_allowed = perch_fetch::next_allowed_time(now, &hours, &days);
        if now_allowed > now {
            now_allowed
        } else {
            first_allowed
        }
    } else {
        first_allowed
    };
    if allowed > at {
        return Decision {
            at: allowed,
            reason: "RSS excluded hours/days",
        };
    }
    Decision { at, reason }
}

pub(super) fn reconcile(feed: &mut Feed, settings: &ConfigSet, now: i64) -> bool {
    let value = decision(feed, settings, now);
    let preserve_legacy = history(feed).is_none()
        && value.at == NEVER
        && feed.next_fetch != NEVER
        && feed.next_fetch > now;
    let changed = preserve_legacy
        || feed.next_fetch != value.at
        || feed.settings.get(REASON).and_then(Value::as_str) != Some(value.reason);
    if changed {
        if !feed.settings.is_object() {
            feed.settings = json!({});
        }
        if preserve_legacy {
            feed.settings[LEGACY] = json!(feed.next_fetch);
        }
        feed.next_fetch = value.at;
        feed.settings[REASON] = json!(value.reason);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_and_global_interval_changes_reuse_attempt_facts() {
        let mut cfg = ConfigSet::default();
        cfg.config.refresh.interval = "60m".to_owned();
        let mut feed = Feed {
            settings: json!({"interval":"manual"}),
            last_fetch: Some(0),
            ..Feed::default()
        };
        record(&mut feed, 0, Outcome::Success, None, Some(None), None);
        reconcile(&mut feed, &cfg, 0);
        assert_eq!(feed.next_fetch, NEVER);
        feed_validation::edit(&mut feed, "interval=\"15m\"").unwrap();
        reconcile(&mut feed, &cfg, 0);
        assert_eq!(feed.next_fetch, 900_000);
        assert!(!refresh::Scope::Due.selects(0, false, false, feed.next_fetch, 899_999));
        assert!(refresh::Scope::Due.selects(0, false, false, feed.next_fetch, 900_000));
        for (setting, expected) in [
            ("interval=\"60m\"", 3_600_000),
            ("interval=\"5m\"", 300_000),
            ("interval=\"60m\"", 3_600_000),
            ("interval=\"manual\"", NEVER),
            ("interval=inherit", 3_600_000),
        ] {
            feed_validation::edit(&mut feed, setting).unwrap();
            reconcile(&mut feed, &cfg, 0);
            assert_eq!(feed.next_fetch, expected);
        }
        cfg.config.refresh.interval = "5m".to_owned();
        reconcile(&mut feed, &cfg, 0);
        assert_eq!(feed.next_fetch, 300_000);
        feed.paused = true;
        assert_eq!(decision(&feed, &cfg, 0).reason, "paused");
        assert!(refresh::Scope::One(0).selects(0, false, true, NEVER, 0));
        resume(&mut feed);
        assert_eq!(decision(&feed, &cfg, 0).at, 300_000);
    }

    #[test]
    fn server_hints_and_passed_time_remain_independent_of_interval_changes() {
        let mut cfg = ConfigSet::default();
        cfg.config.refresh.interval = "1m".to_owned();
        let mut feed = Feed {
            last_fetch: Some(0),
            ..Feed::default()
        };
        record(
            &mut feed,
            0,
            Outcome::Success,
            Some(600),
            Some(Some(1200)),
            None,
        );
        let rule = decision(&feed, &cfg, 5);
        assert_eq!(
            (rule.at, rule.reason),
            (1_200_000, "RSS time to live (TTL)")
        );
        // A 304 preserves earlier HTTP freshness if no headers replace it, and
        // moves the TTL anchor to the most recent successful validation.
        feed.last_fetch = Some(30_000);
        record(&mut feed, 30_000, Outcome::Success, None, None, None);
        assert_eq!(decision(&feed, &cfg, -10_000).at, 1_230_000);
        assert_eq!(decision(&feed, &cfg, 900_000).at, 1_230_000);
        feed.failures = 1;
        record(
            &mut feed,
            40_000,
            Outcome::Transient,
            None,
            None,
            Some(7200),
        );
        assert_eq!(retry_deadline(&feed), 7_240_000);
        assert_eq!(decision(&feed, &cfg, 100).reason, "server Retry-After");
        feed_validation::edit(&mut feed, "interval=\"manual\"").unwrap();
        assert_eq!(decision(&feed, &cfg, 0).at, NEVER);
        assert_eq!(retry_deadline(&feed), 7_240_000);
        feed_validation::edit(&mut feed, "interval=inherit").unwrap();
        feed.settings["rss_skip_hours"] = json!([2]);
        assert_eq!(decision(&feed, &cfg, 3_600_000).at, 10_800_000);
        assert_eq!(decision(&feed, &cfg, 0).reason, "RSS excluded hours/days");
        feed.settings["rss_skip_days"] = json!(["thursday"]);
        assert_eq!(decision(&feed, &cfg, 0).at, 86_400_000);
        assert_eq!(retry_deadline(&feed), 7_240_000);
    }

    #[test]
    fn resuming_inside_an_excluded_window_moves_an_overdue_attempt_forward() {
        let mut cfg = ConfigSet::default();
        cfg.config.refresh.interval = "30m".into();
        let hour = 3_600_000;
        let mut feed = Feed {
            last_fetch: Some(2 * hour),
            settings: json!({"rss_skip_hours":[3]}),
            ..Feed::default()
        };
        record(
            &mut feed,
            2 * hour,
            Outcome::Success,
            None,
            Some(None),
            None,
        );
        let on_time = decision(&feed, &cfg, 2 * hour);
        assert_eq!(on_time.at, 2 * hour + 30 * 60_000);
        let sleeping = decision(&feed, &cfg, 3 * hour + 15 * 60_000);
        assert_eq!(
            (sleeping.at, sleeping.reason),
            (4 * hour, "RSS excluded hours/days")
        );
        assert_eq!(decision(&feed, &cfg, 4 * hour).at, on_time.at);
        feed.settings["rss_skip_days"] = json!(["friday"]);
        assert_eq!(decision(&feed, &cfg, 24 * hour + 2 * hour).at, 48 * hour);
    }

    #[test]
    fn failures_do_not_renew_rss_ttl_and_legacy_deadlines_are_conservative() {
        let mut cfg = ConfigSet::default();
        cfg.config.refresh.interval = "1m".to_owned();
        let mut feed = Feed {
            next_fetch: 7_200_000,
            last_fetch: Some(0),
            ..Feed::default()
        };
        assert_eq!(decision(&feed, &cfg, 0).at, 7_200_000);
        record(&mut feed, 0, Outcome::Success, Some(600), Some(None), None);
        assert_eq!(decision(&feed, &cfg, 0).reason, "HTTP cache freshness");
        assert_eq!(decision(&feed, &cfg, 0).at, 600_000);
        feed.failures = 3;
        record(&mut feed, 60_000, Outcome::Transient, None, None, None);
        let rule = decision(&feed, &cfg, 0);
        assert_eq!((rule.at, rule.reason), (3_660_000, "failure backoff"));
        feed.failures = 0;
        feed.last_fetch = Some(4_000_000);
        record(
            &mut feed,
            4_000_000,
            Outcome::Success,
            Some(0),
            Some(None),
            None,
        );
        assert_eq!(decision(&feed, &cfg, 0).at, 4_060_000);
    }
}
