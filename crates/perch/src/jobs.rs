//! Bounded same-profile jobs owned by the interactive reader.
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Result, bail};
use perch_app::{refresh::Scope, wire::Output};
use serde::Serialize;
use serde_json::json;

use crate::{
    cli::{BackgroundCmd, Format, JobCmd, UpdateArgs},
    engine::{Engine, error_code, error_output, now},
    output::render,
};

const JOB_CAP: usize = 4;
const HISTORY_CAP: usize = 32;
const MAX_OUTPUT: usize = 1024 * 1024;

#[derive(Default)]
pub struct Progress {
    pub cancel: Arc<AtomicBool>,
    pub(crate) publication: Mutex<()>,
    pub total: AtomicUsize,
    pub complete: AtomicUsize,
}

impl Progress {
    /// Serialize a late cancellation with the irreversible no-clobber rename.
    pub(super) fn publication_permit(&self) -> perch_storage::Result<MutexGuard<'_, ()>> {
        let permit = lock(&self.publication);
        if self.cancel.load(Ordering::Acquire) {
            return Err(perch_storage::Error::Cancelled);
        }
        Ok(permit)
    }

    pub(super) fn request_cancel(&self) {
        let _permit = lock(&self.publication);
        self.cancel.store(true, Ordering::Release);
    }

    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(perch_storage::Error::Cancelled.into());
        }
        Ok(())
    }

    pub fn report(&self, complete: usize, total: usize) {
        self.total.store(total, Ordering::Release);
        self.complete.store(complete, Ordering::Release);
    }
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Queued,
    Running,
    Succeeded,
    Partial,
    Failed,
    Cancelled,
}

impl Stage {
    fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

struct Job {
    progress: Arc<Progress>,
    status: Arc<Mutex<Status>>,
    result: Arc<Mutex<Option<Output>>>,
    privacy_epoch: Option<u64>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Clone, Serialize)]
struct Status {
    id: u64,
    kind: &'static str,
    state: Stage,
    submitted_ms: i64,
    completed_ms: Option<i64>,
    failures: usize,
    added: usize,
    updated: usize,
    exit_code: Option<u8>,
    notice: Option<&'static str>,
}

#[derive(Default)]
pub struct Registry {
    sequence: AtomicU64,
    jobs: Mutex<BTreeMap<u64, Job>>,
    heavy: Arc<Mutex<()>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Completed {
    stage: Stage,
    output: Output,
    notice: Option<&'static str>,
    counters: (usize, usize, usize),
}

impl Completed {
    fn stopped(notice: &'static str) -> Self {
        Self {
            stage: Stage::Cancelled,
            output: Output::failure(7, notice),
            notice: Some(notice),
            counters: (0, 0, 0),
        }
    }

    fn finished(output: Output) -> Self {
        let stage = match output.code {
            0 => Stage::Succeeded,
            7 => Stage::Partial,
            _ => Stage::Failed,
        };
        Self {
            stage,
            output,
            notice: None,
            counters: (0, 0, 0),
        }
    }
}

impl Registry {
    pub fn submit_refresh(
        &self,
        engine: Arc<Engine>,
        args: UpdateArgs,
        format: Format,
    ) -> Result<Output> {
        if engine.stopping() || engine.read_only {
            bail!("The reader cannot accept background updates.");
        }
        self.submit("update", format, None, move |work, stage| {
            let scope = args
                .feed
                .map_or(if args.all { Scope::All } else { Scope::Due }, Scope::One);
            while work.check().is_ok() && !engine.stopping() {
                stage(Stage::Running);
                let outcome = engine.refresh_observed(scope, args.force, Some(work));
                if !engine.stopping()
                    && work.check().is_ok()
                    && outcome.as_ref().is_err_and(|error| error_code(error) == 8)
                {
                    stage(Stage::Queued);
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
                if work.check().is_err() || engine.stopping() {
                    return Completed::stopped(
                        "Completed feed transactions were retained; pending feeds were cancelled.",
                    );
                }
                return match outcome {
                    Ok(reports) => {
                        let failures = reports.iter().filter(|row| row.code != 0).count();
                        let counters = (
                            failures,
                            reports.iter().map(|row| row.added).sum(),
                            reports.iter().map(|row| row.updated).sum(),
                        );
                        let all_failed = !reports.is_empty() && failures == reports.len();
                        let code = if all_failed {
                            reports.iter().map(|row| row.code).max().unwrap_or(1)
                        } else if failures > 0 {
                            7
                        } else {
                            0
                        };
                        let mut completed = Completed::finished(
                            render(
                                format,
                                json!(
                                    reports
                                        .into_iter()
                                        .map(|row| row.into_json())
                                        .collect::<Vec<_>>()
                                ),
                            )
                            .map(|mut out| {
                                out.code = code;
                                out
                            })
                            .unwrap_or_else(error_output),
                        );
                        completed.counters = counters;
                        completed
                    }
                    Err(error) => {
                        let mut completed = Completed::finished(error_output(error));
                        completed.notice = Some("Check the feed history or doctor for details.");
                        completed
                    }
                };
            }
            Completed::stopped("The update was cancelled before it started.")
        })
    }

    pub fn submit_long(
        &self,
        engine: Arc<Engine>,
        command: BackgroundCmd,
        format: Format,
    ) -> Result<Output> {
        if engine.stopping() || engine.read_only {
            bail!("The reader cannot accept background jobs.");
        }
        if let BackgroundCmd::Search(args) = &command
            && !args.count
            && !args.limit.is_some_and(|limit| (1..=256).contains(&limit))
        {
            return Ok(Output::failure(
                2,
                "A background search listing requires --limit 1 through 256, or use --count.",
            ));
        }
        if let BackgroundCmd::RuleApply { articles, yes } = &command
            && articles.is_empty()
            && !yes
        {
            return Ok(Output::failure(
                2,
                "Applying rules to the whole profile requires --yes.",
            ));
        }
        let heavy = self.heavy.clone();
        let epoch = matches!(&command, BackgroundCmd::Search(_)).then(|| engine.privacy_epoch());
        self.submit(command.kind(), format, epoch, move |work, stage| {
            let _permit = loop {
                if work.check().is_err() || engine.stopping() {
                    return Completed::stopped("The operation was cancelled before it started.");
                }
                match heavy.try_lock() {
                    Ok(permit) => break permit,
                    Err(TryLockError::Poisoned(lock)) => break lock.into_inner(),
                    Err(TryLockError::WouldBlock) => {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            };
            stage(Stage::Running);
            match engine.execute_background(command, format, work) {
                Ok(output) => Completed::finished(output),
                Err(error)
                    if matches!(error.downcast_ref(), Some(perch_storage::Error::Cancelled)) =>
                {
                    Completed::stopped(
                        "Cancellation was acknowledged before publication or commit.",
                    )
                }
                Err(error) => Completed::finished(error_output(error)),
            }
        })
    }

    fn submit(
        &self,
        kind: &'static str,
        format: Format,
        privacy_epoch: Option<u64>,
        task: impl FnOnce(&Progress, &dyn Fn(Stage)) -> Completed + Send + 'static,
    ) -> Result<Output> {
        let mut jobs = lock(&self.jobs);
        jobs.values_mut().for_each(|job| {
            if job.worker.as_ref().is_some_and(JoinHandle::is_finished)
                && let Some(worker) = job.worker.take()
            {
                let _ = worker.join();
            }
        });
        if jobs
            .values()
            .filter(|job| lock(&job.status).state.active())
            .count()
            >= JOB_CAP
        {
            return Ok(Output::failure(8, "The background job queue is full."));
        }
        while jobs.len() >= HISTORY_CAP {
            let Some(id) = jobs
                .iter()
                .find(|(_, job)| !lock(&job.status).state.active())
                .map(|(id, _)| *id)
            else {
                break;
            };
            if let Some(mut removed) = jobs.remove(&id)
                && let Some(worker) = removed.worker.take()
            {
                let _ = worker.join();
            }
        }
        let id = self
            .sequence
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let status = Arc::new(Mutex::new(Status {
            id,
            kind,
            state: Stage::Queued,
            submitted_ms: now(),
            completed_ms: None,
            failures: 0,
            added: 0,
            updated: 0,
            exit_code: None,
            notice: None,
        }));
        let progress = Arc::new(Progress::default());
        let result = Arc::new(Mutex::new(None));
        let work = progress.clone();
        let status_update = status.clone();
        let stored = result.clone();
        let worker = thread::Builder::new()
            .name(format!("perch-job-{id}"))
            .spawn(move || {
                let stage = |value| lock(&status_update).state = value;
                let mut completed =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(&work, &stage)))
                        .unwrap_or_else(|_| {
                            Completed::finished(Output::failure(
                                1,
                                "The background worker stopped unexpectedly.",
                            ))
                        });
                if completed
                    .output
                    .stdout
                    .len()
                    .saturating_add(completed.output.stderr.len())
                    > MAX_OUTPUT
                {
                    completed.output.stdout.clear();
                    completed.output.stderr =
                        "The result exceeds the 1 MiB job history limit; inspect the job status."
                            .into();
                    if kind == "search" {
                        completed.output.code = 1;
                        completed.stage = Stage::Failed;
                    }
                }
                let mut current = lock(&status_update);
                current.completed_ms = Some(now());
                current.state = completed.stage;
                current.exit_code = Some(completed.output.code);
                current.notice = completed.notice;
                (current.failures, current.added, current.updated) = completed.counters;
                *lock(&stored) = Some(completed.output);
            })?;
        jobs.insert(
            id,
            Job {
                progress,
                status,
                result,
                privacy_epoch,
                worker: Some(worker),
            },
        );
        render(format, json!({"job_id":id,"state":"accepted"}))
    }

    pub fn command(&self, cmd: JobCmd, format: Format, privacy_epoch: u64) -> Result<Output> {
        let data = lock(&self.jobs);
        let view = |job: &Job| {
            let status = lock(&job.status).clone();
            let mut row = serde_json::to_value(&status).unwrap_or_default();
            row["submitted_at"] = crate::output::time(status.submitted_ms);
            row["completed_at"] = status
                .completed_ms
                .map(crate::output::time)
                .unwrap_or_default();
            if let Some(map) = row.as_object_mut() {
                map.remove("submitted_ms");
                map.remove("completed_ms");
            }
            row["total"] = json!(job.progress.total.load(Ordering::Acquire));
            row["complete"] = json!(job.progress.complete.load(Ordering::Acquire));
            row
        };
        match cmd {
            JobCmd::Start { .. } => Ok(Output::failure(
                8,
                "Background jobs require a running terminal reader for this profile.",
            )),
            JobCmd::List => render(
                format,
                json!(data.values().rev().map(view).collect::<Vec<_>>()),
            ),
            JobCmd::Status { id } => match data.get(&id) {
                Some(job) => render(format, view(job)),
                None => Ok(Output::failure(2, "No such background job.")),
            },
            JobCmd::Result { id } => {
                let Some(job) = data.get(&id) else {
                    return Ok(Output::failure(2, "No such background job."));
                };
                if job
                    .privacy_epoch
                    .is_some_and(|epoch| epoch != privacy_epoch)
                {
                    return Ok(Output::failure(
                        3,
                        "Search results were invalidated by a privacy change. Run the search again.",
                    ));
                }
                let result = lock(&job.result);
                Ok(result.as_ref().map_or_else(
                    || Output::failure(8, "The background job has not completed."),
                    |out| Output {
                        code: out.code,
                        stdout: out.stdout.clone(),
                        stderr: out.stderr.clone(),
                    },
                ))
            }
            JobCmd::Cancel { id } => {
                let Some(job) = data.get(&id) else {
                    return Ok(Output::failure(2, "No such background job."));
                };
                let requested = lock(&job.status).state.active();
                if requested {
                    job.progress.request_cancel();
                }
                render(format, json!({"job_id":id,"cancel_requested":requested}))
            }
        }
    }

    pub fn invalidate_private_jobs(&self) {
        for job in lock(&self.jobs).values() {
            let status = lock(&job.status);
            if matches!(status.kind, "search" | "backup") && status.state.active() {
                job.progress.request_cancel();
            }
            if status.kind == "search" {
                // Job results are ephemeral and can contain results that
                // matched the old protected policy even without article body.
                *lock(&job.result) = None;
            }
        }
    }

    pub fn cancel_all(&self) {
        for job in lock(&self.jobs).values() {
            job.progress.request_cancel();
        }
    }

    pub fn drain(&self) {
        let mut workers = Vec::new();
        {
            let mut jobs = lock(&self.jobs);
            for job in jobs.values_mut() {
                job.progress.request_cancel();
                if let Some(worker) = job.worker.take() {
                    workers.push(worker);
                }
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(output: Output) -> u64 {
        assert_eq!(output.code, 0);
        serde_json::from_str::<serde_json::Value>(&output.stdout).unwrap()["job_id"]
            .as_u64()
            .unwrap()
    }

    #[test]
    fn a_full_queue_refuses_further_work_and_drain_retains_results() {
        let jobs = Registry::default();
        let mut ids = Vec::new();
        for _ in 0..JOB_CAP {
            ids.push(id(jobs
                .submit("test", Format::Json, None, |work, stage| {
                    stage(Stage::Running);
                    while work.check().is_ok() {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Completed::stopped("stopped")
                })
                .unwrap()));
        }
        let refused = jobs
            .submit("test", Format::Json, None, |_, _| {
                panic!("overflow work must never be admitted")
            })
            .unwrap();
        assert_eq!(refused.code, 8);
        assert_eq!(
            jobs.command(JobCmd::Result { id: ids[0] }, Format::Json, 0)
                .unwrap()
                .code,
            8
        );
        jobs.command(JobCmd::Cancel { id: ids[0] }, Format::Json, 0)
            .unwrap();
        jobs.drain();
        for id in ids {
            let output = jobs
                .command(JobCmd::Result { id }, Format::Json, 0)
                .unwrap();
            assert_eq!(output.code, 7);
            assert_eq!(output.stderr, "stopped");
        }
    }

    #[test]
    fn a_privacy_epoch_invalidates_a_finished_search_and_stops_pending_reads() {
        let jobs = Registry::default();
        let old = id(jobs
            .submit("search", Format::Json, Some(4), |_, _| {
                Completed::finished(Output {
                    stdout: "old synthetic membership".into(),
                    ..Output::default()
                })
            })
            .unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let result = jobs
                .command(JobCmd::Result { id: old }, Format::Json, 4)
                .unwrap();
            if result.code == 0 {
                assert_eq!(result.stdout, "old synthetic membership");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let pending = id(jobs
            .submit("search", Format::Json, Some(4), |work, state| {
                state(Stage::Running);
                while work.check().is_ok() {
                    thread::sleep(Duration::from_millis(1));
                }
                Completed::stopped("stopped")
            })
            .unwrap());
        jobs.invalidate_private_jobs();
        jobs.drain();
        for job in [old, pending] {
            let result = jobs
                .command(JobCmd::Result { id: job }, Format::Json, 5)
                .unwrap();
            assert_eq!(result.code, 3);
            assert!(result.stdout.is_empty());
            assert!(result.stderr.contains("Run the search again"));
        }
        let status = jobs
            .command(JobCmd::Status { id: pending }, Format::Json, 5)
            .unwrap();
        assert!(status.stdout.contains("cancelled"));
    }

    #[test]
    fn a_result_over_the_history_bound_cannot_fill_memory() {
        let jobs = Registry::default();
        let id = id(jobs
            .submit("search", Format::Json, Some(0), |_, _| {
                Completed::finished(Output {
                    stdout: "x".repeat(MAX_OUTPUT + 1),
                    ..Output::default()
                })
            })
            .unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let result = jobs
                .command(JobCmd::Result { id }, Format::Json, 0)
                .unwrap();
            if result.code != 8 {
                assert_eq!(result.code, 1);
                assert!(result.stdout.is_empty());
                assert!(result.stderr.contains("history limit"));
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        jobs.drain();
    }
}
