//! Coalesce SQLite sidebar summaries without starving the terminal worker or
//! publishing a stale result over a newer profile generation.
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use perch_storage::{Result, Store, UnreadCounts};

const QUIET: Duration = Duration::from_millis(125);
const RETRY: Duration = Duration::from_secs(1);

struct Worker {
    generation: u64,
    cancelled: Arc<AtomicBool>,
    task: JoinHandle<Result<UnreadCounts>>,
}

#[derive(Default)]
pub(super) struct Summaries {
    running: Option<Worker>,
    want: Option<(u64, Instant)>,
    shown: Option<(u64, UnreadCounts)>,
    global: Option<(u64, i64)>,
}

impl Summaries {
    pub(super) fn counts(&self) -> Option<&UnreadCounts> {
        self.shown.as_ref().map(|(_, counts)| counts)
    }

    pub(super) fn total(&self, generation: u64) -> Option<i64> {
        self.shown
            .as_ref()
            .filter(|(seen, _)| *seen == generation)
            .map(|(_, counts)| counts.total)
            .or_else(|| {
                self.global
                    .filter(|(seen, _)| *seen == generation)
                    .map(|(_, n)| n)
            })
    }

    pub(super) fn record_total(&mut self, generation: u64, total: i64) {
        self.global = Some((generation, total));
    }

    /// Promote an exact cached summary after the single writer commits one
    /// known transition. Missing or stale summaries fall back to the normal
    /// coalesced refresh, never to subtracting from a different generation.
    pub(super) fn mark_read(&mut self, before: u64, after: u64, delta: &UnreadCounts) {
        if let Some((seen, total)) = &mut self.global
            && *seen == before
            && delta.total >= 0
            && *total >= delta.total
        {
            *seen = after;
            *total -= delta.total;
        }
        if let Some((seen, counts)) = &mut self.shown
            && *seen == before
            && subtract(counts, delta)
        {
            *seen = after;
        }
    }

    /// Debounce a burst of version changes, cancel obsolete SQL, and run at most
    /// one query at a time. A previous successful count can remain visible
    /// while waiting, but a stale worker is never accepted.
    pub(super) fn poll(&mut self, path: &Path, generation: u64, now: Instant) -> bool {
        match self.want {
            None => self.want = Some((generation, now)),
            Some((seen, _)) if seen != generation => {
                self.want = Some((generation, now + QUIET));
                if let Some(worker) = &self.running {
                    worker.cancelled.store(true, Ordering::Release);
                }
            }
            _ => {}
        }
        if self
            .running
            .as_ref()
            .is_some_and(|worker| worker.task.is_finished())
            && let Some(worker) = self.running.take()
        {
            let result = worker.task.join();
            if worker.generation == generation && !worker.cancelled.load(Ordering::Acquire) {
                if let Ok(Ok(counts)) = result {
                    self.shown = Some((generation, counts));
                    return true;
                }
                // A transient SQLite open/checkpoint conflict must not spawn a
                // new worker on each terminal poll.
                self.want = Some((generation, now + RETRY));
            }
        }
        let fresh = self
            .shown
            .as_ref()
            .is_some_and(|(seen, _)| *seen == generation);
        if self.running.is_none()
            && !fresh
            && self.want.is_some_and(|(_, after)| now >= after)
            && path.is_file()
        {
            let path = path.to_path_buf();
            let cancelled = Arc::new(AtomicBool::new(false));
            let stop = cancelled.clone();
            if let Ok(task) = thread::Builder::new()
                .name("perch-unread-summary".into())
                .spawn(move || Store::reader(path)?.unread_counts_with_cancel(stop))
            {
                self.running = Some(Worker {
                    generation,
                    cancelled,
                    task,
                });
            } else {
                self.want = Some((generation, now + RETRY));
            }
        }
        false
    }
}

fn can_subtract<K: Ord>(counts: &BTreeMap<K, i64>, delta: &BTreeMap<K, i64>) -> bool {
    delta
        .iter()
        .all(|(key, n)| *n >= 0 && counts.get(key).copied().unwrap_or(0) >= *n)
}

fn subtract_map<K: Ord>(counts: &mut BTreeMap<K, i64>, delta: &BTreeMap<K, i64>) {
    for (key, n) in delta {
        if let Some(count) = counts.get_mut(key) {
            *count -= n;
            if *count == 0 {
                counts.remove(key);
            }
        }
    }
}

fn subtract(counts: &mut UnreadCounts, delta: &UnreadCounts) -> bool {
    let scalars = [
        (&mut counts.total, delta.total),
        (&mut counts.starred, delta.starred),
        (&mut counts.read_later, delta.read_later),
        (&mut counts.hidden, delta.hidden),
        (&mut counts.unconfirmed, delta.unconfirmed),
        (&mut counts.archived, delta.archived),
    ];
    if scalars.iter().any(|(count, n)| *n < 0 || **count < *n)
        || !can_subtract(&counts.feeds, &delta.feeds)
        || !can_subtract(&counts.folders, &delta.folders)
    {
        return false;
    }
    for (count, n) in scalars {
        *count -= n;
    }
    subtract_map(&mut counts.feeds, &delta.feeds);
    subtract_map(&mut counts.folders, &delta.folders);
    true
}

impl Drop for Summaries {
    fn drop(&mut self) {
        if let Some(worker) = self.running.take() {
            worker.cancelled.store(true, Ordering::Release);
            let _ = worker.task.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_read_advances_summary_and_known_total_without_a_worker() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("db.sqlite");
        Store::open(&path).unwrap();
        let now = Instant::now();
        let full = UnreadCounts {
            total: 2,
            feeds: BTreeMap::from([(10, 1), (11, 2)]),
            folders: BTreeMap::from([("Tech".into(), 2), ("Tech/Rust".into(), 1)]),
            starred: 1,
            ..UnreadCounts::default()
        };
        let delta = UnreadCounts {
            total: 1,
            feeds: BTreeMap::from([(10, 1), (11, 1)]),
            folders: BTreeMap::from([("Tech".into(), 1), ("Tech/Rust".into(), 1)]),
            starred: 1,
            ..UnreadCounts::default()
        };
        let mut summaries = Summaries {
            shown: Some((3, full.clone())),
            global: Some((3, full.total)),
            running: None,
            want: None,
        };
        summaries.mark_read(1, 2, &delta);
        assert_eq!(summaries.counts(), Some(&full));
        assert_eq!(summaries.total(3), Some(2));
        summaries.mark_read(3, 4, &delta);
        assert_eq!(summaries.total(4), Some(1));
        assert_eq!(summaries.total(3), None);
        let counts = summaries.counts().unwrap();
        assert_eq!(counts.feeds, BTreeMap::from([(11, 1)]));
        assert_eq!(counts.folders, BTreeMap::from([("Tech".into(), 1)]));
        assert_eq!(counts.starred, 0);
        assert!(!summaries.poll(&path, 4, now + QUIET));
        assert!(summaries.running.is_none());
    }

    #[test]
    fn queued_or_inconsistent_summary_never_acquires_an_exact_generation() {
        let mut summaries = Summaries {
            shown: Some((
                3,
                UnreadCounts {
                    total: 1,
                    ..UnreadCounts::default()
                },
            )),
            global: Some((4, 2)),
            running: None,
            want: None,
        };
        let delta = UnreadCounts {
            total: 1,
            feeds: BTreeMap::from([(10, 1)]),
            ..UnreadCounts::default()
        };
        summaries.mark_read(3, 4, &delta);
        assert_eq!(summaries.shown.as_ref().unwrap().0, 3);
        assert_eq!(summaries.counts().unwrap().total, 1);
        assert_eq!(summaries.total(4), Some(2));
        summaries.mark_read(4, 5, &delta);
        assert_eq!(summaries.total(5), Some(1));
        assert_eq!(summaries.counts().unwrap().total, 1);
    }

    #[test]
    fn a_burst_coalesces_and_stale_results_cannot_replace_the_cache() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("db.sqlite");
        Store::open(&path).unwrap();
        let now = Instant::now();
        let mut summaries = Summaries::default();
        assert!(!summaries.poll(&path, 1, now));
        assert!(summaries.running.is_some());
        assert!(!summaries.poll(&path, 2, now + Duration::from_millis(1)));
        assert_eq!(summaries.want.unwrap().0, 2);
        assert!(summaries.shown.is_none());
        assert!(!summaries.poll(&path, 3, now + Duration::from_millis(2)));
        let limit = Instant::now() + Duration::from_secs(2);
        let ready = now + QUIET + Duration::from_millis(2);
        loop {
            if summaries.poll(&path, 3, ready) {
                break;
            }
            assert!(Instant::now() < limit);
            thread::yield_now();
        }
        assert_eq!(summaries.shown.as_ref().unwrap().0, 3);
        assert!(!summaries.poll(&path, 3, ready + RETRY));
        assert!(summaries.running.is_none());
    }
}
