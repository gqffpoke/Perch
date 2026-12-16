//! Coalesce SQLite sidebar summaries without starving the terminal worker or
//! publishing a stale result over a newer profile generation.
use std::{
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
}

impl Summaries {
    pub(super) fn counts(&self) -> Option<&UnreadCounts> {
        self.shown.as_ref().map(|(_, counts)| counts)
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
