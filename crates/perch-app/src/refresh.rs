//! Update policy used by both the CLI and the auto-refresh driver.

use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
    time::{Instant, sleep_until},
};
use url::Url;

/// Default delay between successful updates in milliseconds.
pub const DEFAULT_INTERVAL: i64 = 15 * 60 * 1000;
/// A suspended subscription has no periodic deadline.
pub const NEVER: i64 = i64::MAX;

/// Work requested by the user (or by the scheduler).
#[derive(Clone, Copy, Debug)]
pub enum Scope {
    /// Check enabled subscriptions whose deadline elapsed.
    Due,
    /// Check all non-archived subscriptions, including paused ones.
    All,
    /// Recheck subscriptions that failed previously.
    Failed,
    /// Check a single subscription, including paused ones.
    One(i64),
}

impl Scope {
    /// Check whether the subscription should be processed.
    pub fn selects(self, id: i64, archived: bool, paused: bool, due: i64, now: i64) -> bool {
        if archived {
            return false;
        }
        match self {
            Self::Due => !paused && due <= now,
            Self::All | Self::Failed => true,
            Self::One(wanted) => id == wanted,
        }
    }
}

/// Class of observed result; never contains secrets.
#[derive(Clone, Copy, Debug)]
pub enum Outcome {
    /// A successful initial, changed, or conditional fetch.
    Success,
    /// Retryable transport, storage or syntax failure.
    Transient,
    /// Credentials are needed.
    Auth,
    /// A permanent denial or missing URL; retry infrequently.
    Inaccessible,
    /// The endpoint asked to be retired.
    Gone,
}

/// Calculate a new deadline respecting feed interval and server delay hints.
/// Pause a retired endpoint or a subscription configured for manual updates.
pub fn next_deadline(
    now: i64,
    interval_ms: Option<i64>,
    outcome: Outcome,
    consecutive_failures: u32,
    server_delay_seconds: Option<u64>,
    stable_key: i64,
) -> i64 {
    let Some(interval) = interval_ms else {
        return NEVER;
    };
    let floor = match outcome {
        Outcome::Success => 0,
        Outcome::Transient => (DEFAULT_INTERVAL
            * (1 << consecutive_failures.saturating_sub(1).min(5)))
        .min(6 * 60 * 60 * 1000),
        Outcome::Auth => 60 * 60 * 1000,
        Outcome::Inaccessible => 6 * 60 * 60 * 1000,
        Outcome::Gone => return NEVER,
    };
    let server_delay = server_delay_seconds
        .unwrap_or(0)
        .saturating_mul(1000)
        .min(i64::MAX as u64) as i64;
    let delay = interval.max(60_000).max(floor).max(server_delay);
    let jitter = stable_key.wrapping_mul(1_103_515_245).rem_euclid(3000);
    now.saturating_add(delay).saturating_add(jitter)
}

#[derive(Debug)]
struct Host {
    slots: Arc<Semaphore>,
    next: Mutex<Instant>,
}

/// Global and per-host HTTP admission, independent of wall-clock changes.
#[derive(Debug)]
pub struct Admission {
    hosts: Mutex<HashMap<String, Arc<Host>>>,
    global: Arc<Semaphore>,
    per_host: usize,
    spacing: Duration,
}

impl Default for Admission {
    fn default() -> Self {
        Self::new(16, 2, Duration::from_secs(1))
    }
}

/// An active request; dropping this releases both concurrency slots.
pub struct Permit {
    _global: OwnedSemaphorePermit,
    _host: OwnedSemaphorePermit,
}

impl Admission {
    /// Set rate ceilings. User settings may be stricter than the network safety defaults.
    pub fn new(total: usize, per_host: usize, spacing: Duration) -> Self {
        Self {
            hosts: Mutex::default(),
            global: Arc::new(Semaphore::new(total.clamp(1, 16))),
            per_host: per_host.clamp(1, 2),
            spacing: spacing.max(Duration::from_secs(1)),
        }
    }
    /// Reserve a slot without blocking the executor, allowing one start per
    /// host per second and at most two in-flight connections per host.
    ///
    /// # Errors
    /// Returns an error if the URL doesn't have a network host.
    pub async fn acquire(&self, url: &str) -> Result<Permit, url::ParseError> {
        let parsed = Url::parse(url)?;
        let key = parsed
            .host_str()
            .ok_or(url::ParseError::EmptyHost)?
            .to_owned();
        let host = {
            let mut hosts = self.hosts.lock().await;
            if hosts.len() >= 1024 && !hosts.contains_key(&key) {
                hosts.retain(|_, item| Arc::strong_count(item) > 1);
            }
            hosts
                .entry(key)
                .or_insert_with(|| {
                    Arc::new(Host {
                        slots: Arc::new(Semaphore::new(self.per_host)),
                        next: Mutex::new(Instant::now()),
                    })
                })
                .clone()
        };
        let slot = host
            .slots
            .clone()
            .acquire_owned()
            .await
            .expect("host admission never closes");
        let mut next = host.next.lock().await;
        sleep_until(*next).await;
        let global = self
            .global
            .clone()
            .acquire_owned()
            .await
            .expect("admission never closes");
        *next = Instant::now() + self.spacing;
        Ok(Permit {
            _global: global,
            _host: slot,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_does_not_create_extra_jobs() {
        assert!(Scope::Due.selects(3, false, false, 20, 4000));
        assert!(!Scope::Due.selects(3, false, false, 4001, 4000));
        assert!(!Scope::Due.selects(3, false, true, 20, 4000));
        assert!(Scope::All.selects(3, false, true, 20, 4000));
        assert!(!Scope::One(2).selects(3, false, false, 20, 4000));
    }

    #[test]
    fn deadline_respects_largest_delay() {
        assert_eq!(
            next_deadline(1, Some(60_000), Outcome::Transient, 3, Some(10), 0),
            3_600_001
        );
        assert_eq!(
            next_deadline(1, Some(60_000), Outcome::Success, 0, Some(90), 0),
            90_001
        );
        assert_eq!(
            next_deadline(1, Some(60_000), Outcome::Gone, 0, None, 0),
            NEVER
        );
        assert_eq!(next_deadline(1, None, Outcome::Success, 0, None, 0), NEVER);
    }

    #[tokio::test(start_paused = true)]
    async fn distributes_load_per_host() {
        let admission = Admission::default();
        let start = Instant::now();
        let p = admission.acquire("https://example.test/a").await.unwrap();
        let _q = admission.acquire("https://example.test/b").await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(1));
        drop(p);
        let _r = admission.acquire("https://example.test/c").await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        let _other = admission.acquire("https://other.test/a").await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(2));
    }
}
