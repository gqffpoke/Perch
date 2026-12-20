//! One cancellable builder per reader. A progressive prefix and its eventual
//! frozen range are identified by the same token; no profile read transaction
//! is kept by the published ListSnapshot.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use perch_app::probe;
use perch_storage as storage;
use perch_tui::{Page, Response};

use super::{Backend, Snapshot, SnapshotKey, options_for_view, slot_row};

#[derive(Clone, Default)]
pub(super) struct BrowseStop(Arc<Mutex<StopState>>);

#[derive(Default)]
struct StopState {
    closing: bool,
    current: Option<Arc<AtomicBool>>,
}

impl BrowseStop {
    fn register(&self, cancel: Arc<AtomicBool>) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closing {
            cancel.store(true, Ordering::Release);
        }
        state.current = Some(cancel);
    }

    pub(super) fn shutdown(&self) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closing = true;
        if let Some(cancel) = &state.current {
            cancel.store(true, Ordering::Release);
        }
    }
}

pub(super) struct Browse {
    pub(super) token: u64,
    pub(super) prefix: Vec<storage::SnapshotRow>,
    key: SnapshotKey,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<storage::ListSnapshot>>>,
}

impl Browse {
    pub(super) fn building(&self) -> bool {
        self.worker.is_some()
    }
}

impl Drop for Browse {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.cancel.store(true, Ordering::Release);
            let _ = worker.join();
        }
    }
}

fn wait_for_prefix<T>(
    receiver: &mpsc::Receiver<T>,
    interval: Duration,
    mut superseded: impl FnMut() -> bool,
) -> Result<Option<T>> {
    loop {
        match receiver.recv_timeout(interval) {
            Ok(rows) => return Ok(Some(rows)),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            Err(mpsc::RecvTimeoutError::Timeout) if superseded() => {
                return Err(storage::Error::Cancelled.into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn join(worker: JoinHandle<Result<storage::ListSnapshot>>) -> Result<storage::ListSnapshot> {
    worker
        .join()
        .map_err(|_| anyhow!("Browse worker stopped unexpectedly. Reload to retry."))?
}

impl Backend {
    pub(super) fn stop_browse(&mut self) {
        drop(self.browse.take());
    }

    pub(super) fn active_browse_token(&self) -> Option<u64> {
        self.rows
            .as_ref()
            .map(|snapshot| snapshot.token)
            .or_else(|| self.browse.as_ref().map(|browse| browse.token))
    }

    pub(super) fn cancel_browse(&mut self, token: Option<u64>) -> Response {
        if let Some(active) = self.browse.as_ref().filter(|b| Some(b.token) == token) {
            active.cancel.store(true, Ordering::Release);
        }
        Response::Idle
    }

    pub(super) fn finish_browse(&mut self) -> Option<Response> {
        let active = self.browse.as_mut()?;
        if !active.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            return None;
        }
        let worker = active.worker.take()?;
        let token = active.token;
        let result = join(worker);
        if active.cancel.load(Ordering::Acquire) {
            return Some(Response::BrowseFailed {
                snapshot: token,
                error: "List cancelled. Reload to retry.".into(),
            });
        }
        match result {
            Ok(view) => {
                let total = view.total();
                let active = self.browse.take()?;
                self.rows = Some(Snapshot {
                    key: active.key.clone(),
                    token,
                    view,
                });
                Some(Response::BrowseReady {
                    snapshot: token,
                    total,
                })
            }
            Err(error) => Some(Response::BrowseFailed {
                snapshot: token,
                error: browse_error(&error),
            }),
        }
    }

    pub(super) fn begin_browse(
        &mut self,
        key: SnapshotKey,
        offset: usize,
        limit: usize,
        cancel: Arc<AtomicBool>,
    ) -> Result<()> {
        if cancel.load(Ordering::Acquire) {
            return Err(storage::Error::Cancelled.into());
        }
        self.stop_browse();
        if cancel.load(Ordering::Acquire) {
            return Err(storage::Error::Cancelled.into());
        }
        self.rows = None;
        self.prepared = None;
        let token = self.token();
        let options = {
            let _timing = probe::span("browse_app_query_prepare");
            options_for_view(&self.engine, &key)
        };
        // A remembered nonzero rank needs its exact page, never the first
        // page substituted at the wrong offset. New views expose rank zero.
        let prefix_len = if offset == 0 { limit } else { 0 };
        let (tx, rx) = mpsc::sync_channel(1);
        let engine = self.engine.clone();
        let epoch = engine.privacy_epoch();
        let stop = cancel.clone();
        self.browse_stop.register(cancel.clone());
        let worker = thread::Builder::new()
            .name("perch-browse".into())
            .spawn(move || {
                let reader_start = Instant::now();
                engine.read(|db| {
                    probe::duration("browse_reader_connection", reader_start.elapsed());
                    let ready = |rows| {
                        probe::mark("browse_prefix_hydrated");
                        tx.send(rows).map_err(|_| storage::Error::Cancelled)
                    };
                    if probe::active() {
                        let (snapshot, stages) =
                            db.snapshot_progressive_profiled(&options, stop, prefix_len, ready)?;
                        probe::duration("browse_sql_prepare", stages.prepare);
                        if let Some(first) = stages.first_match {
                            probe::duration("browse_first_match", first);
                        }
                        if let Some(prefix) = stages.prefix_ready {
                            probe::duration("browse_first_range", prefix);
                        }
                        probe::duration("browse_prefix_sql_hydration", stages.hydrate_prefix);
                        probe::duration("browse_full_membership_scan", stages.scan);
                        probe::duration("browse_scratch_writes", stages.scratch_write);
                        probe::duration("browse_snapshot_total", stages.total);
                        Ok(snapshot)
                    } else {
                        Ok(db.snapshot_progressive(&options, stop, prefix_len, ready)?)
                    }
                })
            })
            .context("Start browse worker")?;

        if prefix_len == 0 {
            self.rows = Some(Snapshot {
                key,
                token,
                view: join(worker)?,
            });
            return Ok(());
        }

        let prefix = match wait_for_prefix(&rx, Duration::from_millis(100), || {
            if cancel.load(Ordering::Acquire) {
                return true;
            }
            // The normal UI Poll cannot run before the first page, and the
            // periodic engine thread may itself be awaiting a network refresh.
            // Observe policy here as well; a held/stale private result never
            // waits out the SQL limit before the screen can be scrubbed.
            if let Err(message) = self.engine.poll_config() {
                self.messages
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(message);
            }
            self.engine.privacy_held() || self.engine.privacy_epoch() != epoch
        }) {
            Ok(Some(prefix)) => prefix,
            Ok(None) => {
                // Preparation, parsing or cancellation failed before any
                // prefix was available. Join to preserve the real error.
                let view = join(worker).map_err(|error| anyhow!(browse_error(&error)))?;
                self.rows = Some(Snapshot { key, token, view });
                return Ok(());
            }
            Err(error) => {
                cancel.store(true, Ordering::Release);
                drop(rx);
                let _ = join(worker);
                return Err(error);
            }
        };
        probe::mark("browse_app_received_prefix");
        self.browse = Some(Browse {
            key,
            token,
            cancel,
            prefix,
            worker: Some(worker),
        });
        Ok(())
    }

    pub(super) fn listing(
        &mut self,
        key: SnapshotKey,
        offset: usize,
        limit: usize,
        cancel: Arc<AtomicBool>,
        reuse: bool,
    ) -> Result<Response> {
        let same = self.rows.as_ref().is_some_and(|old| old.key == key)
            || self.browse.as_ref().is_some_and(|active| active.key == key);
        let fresh = !reuse || !same;
        let limit = limit.min(1024);
        if fresh {
            self.begin_browse(key, offset, limit, cancel.clone())?;
        }
        if cancel.load(Ordering::Acquire) {
            if fresh {
                self.stop_browse();
                self.rows = None;
            }
            return Err(storage::Error::Cancelled.into());
        }
        let sidebar = match self.load_sidebar() {
            Ok(sidebar) => sidebar,
            Err(error) => {
                if fresh {
                    self.stop_browse();
                }
                return Err(error);
            }
        };
        let (found, total, token, building) = if let Some(current) = self.rows.as_ref() {
            let _timing = probe::span("browse_page_sql_hydration");
            let rows = self
                .engine
                .read(|db| Ok(current.view.page(db, offset, limit, &cancel)?))?;
            (rows, Some(current.view.total()), current.token, false)
        } else {
            let active = self.browse.as_ref().context("No active article view.")?;
            let prefix = &active.prefix;
            let visible = prefix
                .get(offset..offset.saturating_add(limit).min(prefix.len()))
                .unwrap_or_default()
                .to_vec();
            (visible, None, active.token, active.building())
        };
        let rows = {
            let _timing = probe::span("browse_app_row_projection");
            found
                .into_iter()
                .map(|slot| slot_row(slot, &sidebar))
                .collect()
        };
        if cancel.load(Ordering::Acquire) {
            if fresh {
                self.stop_browse();
                self.rows = None;
            }
            return Err(storage::Error::Cancelled.into());
        }
        Ok(Response::List(Page {
            rows,
            total,
            snapshot: Some(token),
            building,
            sources: sidebar.sources,
            visible: sidebar.visible,
            unread: sidebar.unread,
            unread_counts_pending: sidebar.unread_counts_pending,
            last_refresh: sidebar.last,
            next_refresh: sidebar.next,
        }))
    }
}

fn browse_error(error: &anyhow::Error) -> String {
    match error.downcast_ref::<storage::Error>() {
        Some(storage::Error::Cancelled) => "List cancelled. Reload to retry.".into(),
        _ => format!("{error:#}. Reload to retry."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use perch_app::config::Paths;
    use perch_storage::{Change, Entry, Feed};
    use perch_tui::{BulkPhase, Request, Selection};
    use std::{fs, time::Duration};

    fn request(query: &str, offset: usize, reuse: bool) -> Request {
        Request::List {
            query: query.into(),
            feed: None,
            offset,
            limit: 2,
            sort: "fetched".into(),
            descending: true,
            cancel: Arc::new(AtomicBool::new(false)),
            incremental: false,
            reuse,
        }
    }

    fn page(response: Response) -> Page {
        let Response::List(page) = response else {
            panic!("expected an article page");
        };
        page
    }

    fn done(backend: &mut Backend) -> Response {
        let started = Instant::now();
        loop {
            if let Some(response) = backend.finish_browse() {
                return response;
            }
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "browse did not finish"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn entry(number: i64) -> Entry {
        Entry {
            title: format!("Fixture {number}"),
            body: "Preserved body".into(),
            url: format!("https://browse.invalid/{number}"),
            ..Entry::default()
        }
    }

    #[test]
    fn prefix_wait_observes_supersession_even_while_sender_is_busy() {
        let (_still_working, prefix) = mpsc::sync_channel::<Vec<usize>>(1);
        let mut observations = 0;
        let result = wait_for_prefix(&prefix, Duration::from_millis(1), || {
            observations += 1;
            observations == 3
        });
        assert_eq!(observations, 3);
        assert!(matches!(
            result.unwrap_err().downcast_ref::<storage::Error>(),
            Some(storage::Error::Cancelled)
        ));
    }

    #[test]
    fn browse_stop_never_registers_uncancelled_work_after_shutdown() {
        let stop = BrowseStop::default();
        let initial = Arc::new(AtomicBool::new(false));
        stop.register(initial.clone());
        assert!(!initial.load(Ordering::Acquire));
        stop.shutdown();
        assert!(initial.load(Ordering::Acquire));
        let late = Arc::new(AtomicBool::new(false));
        stop.register(late.clone());
        assert!(late.load(Ordering::Acquire));
    }

    #[test]
    fn early_page_same_token_live_state_frozen_arrival_and_bulk_gate() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let config = root.path().join("config");
        fs::create_dir(&data)?;
        fs::create_dir(&config)?;
        fs::write(config.join("config.toml"), "[general]\noffline=true\n")?;
        let engine = Arc::new(Engine::new(
            Paths {
                profile: "default".into(),
                config,
                db: data.join("perch.db"),
                cache: data.join("cache"),
                state: data.join("state"),
                logs: data.join("logs"),
                backups: data.join("backups"),
                data,
            },
            false,
        )?);
        let (feed, ids) = engine.write(|db| {
            let feed = db.add_feed(&Feed {
                url: "https://browse.invalid/feed".into(),
                ..Feed::default()
            })?;
            let ids = (1..=4)
                .map(|i| Ok(db.ingest(feed, &[entry(i)], 1000 + i)?.new[0]))
                .collect::<Result<Vec<_>>>()?;
            Ok((feed, ids))
        })?;
        let mut backend = Backend::new(engine.clone());
        let initial = page(backend.request(request("is:unread", 0, false))?);
        let token = initial.snapshot.unwrap();
        assert!(initial.building && initial.total.is_none());
        assert_eq!(
            initial.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            [ids[3], ids[2]]
        );
        assert!(
            page(backend.request(request("is:unread", 2, true))?)
                .rows
                .is_empty()
        );
        assert!(
            matches!(backend.request(Request::Article(ids[3]))?, Response::Article(a) if a.body == "Preserved body")
        );
        let bulk = Request::Bulk {
            snapshot: token,
            selection: Selection {
                range: Some((0, usize::MAX)),
                ..Selection::default()
            },
            operation: "read".into(),
            value: String::new(),
            phase: BulkPhase::Preview,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        assert!(
            backend
                .request(bulk.clone())
                .unwrap_err()
                .to_string()
                .contains("range is not established")
        );

        engine.change(&[ids[3]], Change::Read(true))?;
        let arrival = engine.write(|db| Ok(db.ingest(feed, &[entry(5)], 1005)?.new[0]))?;
        let refreshed = page(backend.request(Request::Action {
            name: "refresh_rows".into(),
            ids: vec![ids[3], arrival],
            value: token.to_string(),
            feed: None,
        })?);
        assert!(refreshed.building && refreshed.total.is_none());
        assert_eq!(refreshed.snapshot, Some(token));
        assert_eq!(
            refreshed
                .rows
                .iter()
                .map(|r| (r.id, r.read))
                .collect::<Vec<_>>(),
            [(ids[3], true)]
        );
        assert!(
            matches!(done(&mut backend), Response::BrowseReady { snapshot, total: 4 } if snapshot == token)
        );
        let mut stale = request("title:irrelevant", 0, false);
        if let Request::List { cancel, .. } = &mut stale {
            cancel.store(true, Ordering::Release);
        }
        assert!(backend.request(stale).is_err());
        assert_eq!(backend.active_browse_token(), Some(token));
        let unseen = page(backend.request(request("is:unread", 2, true))?);
        assert_eq!(unseen.snapshot, Some(token));
        assert_eq!(
            unseen.rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            [ids[1], ids[0]]
        );
        assert!(matches!(
            backend.request(bulk)?,
            Response::BulkPreview { count: 3, .. }
        ));

        let replaced = page(backend.request(request("", 0, false))?);
        let canceled = replaced.snapshot.unwrap();
        assert_ne!(canceled, token);
        assert_eq!(replaced.rows[0].id, arrival);
        assert!(matches!(backend.cancel_browse(Some(token)), Response::Idle));
        assert!(
            !backend
                .browse
                .as_ref()
                .unwrap()
                .cancel
                .load(Ordering::Acquire)
        );
        assert!(matches!(
            backend.cancel_browse(Some(canceled)),
            Response::Idle
        ));
        assert!(
            matches!(done(&mut backend), Response::BrowseFailed { snapshot, error }
            if snapshot == canceled && error.contains("cancelled"))
        );
        let retained = page(backend.request(request("", 0, true))?);
        assert!(retained.total.is_none() && !retained.building);
        assert_eq!(retained.snapshot, Some(canceled));
        assert_eq!(retained.rows[0].id, arrival);

        let superseded = page(backend.request(request("title:Fixture", 0, false))?);
        let old = backend.browse.as_mut().unwrap();
        let superseded_flag = old.cancel.clone();
        // Exercise a superseded worker whose terminal error has already
        // arrived, but whose Poll has not yet published it.
        join(old.worker.take().unwrap())?;
        old.worker = Some(thread::spawn(
            || Err(storage::Error::SnapshotTimeout.into()),
        ));
        let replacement = page(backend.request(request("title:absent", 0, false))?);
        assert!(superseded_flag.load(Ordering::Acquire));
        assert!(replacement.building && replacement.rows.is_empty());
        assert!(matches!(
            backend.request(Request::Action {
                name: "refresh_rows".into(),
                ids: vec![ids[3]],
                value: superseded.snapshot.unwrap().to_string(),
                feed: None,
            })?,
            Response::Idle
        ));
        assert!(
            matches!(done(&mut backend), Response::BrowseReady { snapshot, total: 0 }
            if Some(snapshot) == replacement.snapshot)
        );
        Ok(())
    }
}
