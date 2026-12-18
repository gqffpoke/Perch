use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use chrono::{Datelike, Local, Utc};
use perch_app::{
    config::{self, ConfigSet, LiveConfig, Paths},
    notifications,
    refresh::{self, Admission, Outcome, Scope},
    wire::Output,
};
use perch_core::{Effects, RuleSet, Trigger};
use perch_fetch::{self as fetch, Auth};
use perch_storage::{
    self as storage, Article, Attachment, Change, Entry, Feed, FetchRecord, Notification,
    SearchOptions, Store,
};
use serde_json::{Value, json};
use tokio::{runtime::Runtime, task::JoinSet};
#[path = "engine_refresh.rs"]
mod engine_refresh;
use engine_refresh::RefreshReport;
#[path = "engine_jobs.rs"]
mod engine_jobs;
#[path = "engine_oauth.rs"]
mod engine_oauth;
#[path = "feed_schedule.rs"]
mod feed_schedule;
#[path = "feed_validation.rs"]
mod feed_validation;
#[cfg(test)]
#[path = "phase3_feed_tests.rs"]
mod phase3_feed_tests;
#[cfg(test)]
#[path = "phase4_config_tests.rs"]
mod phase4_config_tests;

use crate::{
    cli::{
        ArticleCmd, BackupCmd, Command, ConfigCmd, DatabaseCmd, FeedCmd, FolderCmd, Format,
        ImportArgs, RuleCmd, SearchArgs,
    },
    output::{convert_dates, raw, render, time, visible_fields, without},
    resources::{self, Pressure, Resources, Work},
};

pub fn now() -> i64 {
    Utc::now().timestamp_millis()
}

pub(crate) fn feed_deadline(feed: &Feed, settings: &ConfigSet, at: i64) -> i64 {
    feed_schedule::decision(feed, settings, at).at
}

pub(crate) fn feed_stale(feed: &Feed, settings: &ConfigSet, at: i64) -> bool {
    feed_validation::stale(feed, settings, at)
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConfigIssue(String);

impl ConfigIssue {
    pub fn from_error(e: impl ToString) -> Self {
        Self(e.to_string())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{1}")]
struct Known(u8, String);

fn fail(code: u8, text: impl Into<String>) -> anyhow::Error {
    Known(code, text.into()).into()
}

pub fn error_code(error: &anyhow::Error) -> u8 {
    if let Some(known) = error.downcast_ref::<Known>() {
        return known.0;
    }
    if error.is::<ConfigIssue>() {
        return 3;
    }
    if error.is::<storage::Error>() {
        return 4;
    }
    if let Some(error) = error.downcast_ref::<fetch::Error>() {
        return if matches!(error, fetch::Error::Authentication | fetch::Error::OAuth) {
            6
        } else {
            5
        };
    }
    1
}

pub fn error_output(error: anyhow::Error) -> Output {
    Output::failure(error_code(&error), format!("{error:#}"))
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfigApplyFault {
    Capacity,
    Privacy,
    Schedule,
    Commit,
    Logging,
}

pub struct Engine {
    pub paths: Paths,
    pub read_only: bool,
    pub(crate) resources: Resources,
    pub(crate) jobs: crate::jobs::Registry,
    database_recovery: Mutex<Option<String>>,
    live: Arc<Mutex<LiveConfig>>,
    reload_gate: Mutex<()>,
    startup_privacy_hold: AtomicBool,
    privacy_checked_generation: AtomicU64,
    #[cfg(test)]
    reload_fault: Mutex<Option<ConfigApplyFault>>,
    runtime: Runtime,
    write_gate: Mutex<()>,
    refresh_gate: Mutex<()>,
    admit: Mutex<Arc<Admission>>,
    oauth_locks: engine_refresh::AuthLocks,
    feed_dispatch: Arc<Mutex<engine_refresh::FeedDispatchJournal>>,
    retry_monotonic: Mutex<HashMap<i64, Instant>>,
    notices: Mutex<HashMap<i64, i64>>,
    pub focused: AtomicBool,
    pub clicked: Arc<Mutex<Vec<i64>>>,
    started: Mutex<Option<bool>>,
    stopping: Arc<AtomicBool>,
    cancel_fetch: AtomicBool,
    version: AtomicU64,
    config_version: AtomicU64,
    // Dwell-relevant changes only. A global settings generation would reset
    // every pending dwell on an unrelated theme or logging adjustment.
    auto_read_epoch: AtomicU64,
    privacy_epoch: Arc<AtomicU64>,
    last_maintenance: Mutex<Option<i64>>,
    last_user_activity: AtomicI64,
    cache_checked: Mutex<i64>,
    logging: Mutex<Option<crate::logging::Control>>,
    logging_requested: AtomicBool,
    late_log_guard: Mutex<Option<tracing_appender::non_blocking::WorkerGuard>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn public_name(v: &str) -> String {
    v.chars().filter(|c| !c.is_control()).take(240).collect()
}

impl Engine {
    pub fn new(paths: Paths, read_only: bool) -> Result<Self> {
        let config_span = perch_app::probe::span("configuration_load_validate");
        let live = LiveConfig::open(&paths.config);
        drop(config_span);
        let service_span = perch_app::probe::span("engine_services");
        let admit = build_admission(live.current());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()?;
        let resources = Resources::default();
        if !read_only {
            resources.observe(&paths.data, &paths.cache);
        }
        drop(service_span);
        Ok(Self {
            paths,
            resources,
            jobs: crate::jobs::Registry::default(),
            database_recovery: Mutex::default(),
            read_only,
            live: Arc::new(Mutex::new(live)),
            reload_gate: Mutex::default(),
            startup_privacy_hold: false.into(),
            privacy_checked_generation: 0.into(),
            #[cfg(test)]
            reload_fault: Mutex::default(),
            runtime,
            write_gate: Mutex::new(()),
            refresh_gate: Mutex::new(()),
            admit: Mutex::new(admit),
            oauth_locks: Arc::default(),
            feed_dispatch: Arc::default(),
            retry_monotonic: Mutex::default(),
            notices: Mutex::default(),
            focused: true.into(),
            clicked: Arc::default(),
            started: Mutex::default(),
            stopping: Arc::default(),
            cancel_fetch: false.into(),
            version: 0.into(),
            config_version: 0.into(),
            auto_read_epoch: 0.into(),
            privacy_epoch: Arc::new(AtomicU64::new(0)),
            last_maintenance: Mutex::new(None),
            last_user_activity: AtomicI64::new(now()),
            cache_checked: Mutex::default(),
            logging: Mutex::default(),
            logging_requested: false.into(),
            late_log_guard: Mutex::default(),
        })
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.cancel_fetch();
    }
    pub fn enter_database_recovery(&self, error: &anyhow::Error) {
        self.auto_read_epoch.fetch_add(1, Ordering::Release);
        if error
            .downcast_ref::<storage::Error>()
            .is_some_and(|e| e.is_space_pressure() || e.is_durability_failure())
        {
            self.resources.failed_write(&self.paths.cache);
        } else {
            tracing::warn!(
                kind = error_code(error),
                "Profile is in database recovery mode"
            );
            *lock(&self.database_recovery)=Some("The profile DB could not be opened for writing. Run database check, recover to an empty profile from a known backup, or repair access and run database resume. The existing data was not reset.".to_owned());
        }
        self.config_version.fetch_add(1, Ordering::Release);
    }
    pub fn storage_recovery(&self) -> Option<String> {
        lock(&self.database_recovery).clone().or_else(|| {
            (self.resources.health().phase == Pressure::ReadOnly)
                .then(|| Pressure::ReadOnly.message().to_owned())
        })
    }
    pub fn allow_work(&self, work: Work) -> Result<()> {
        self.guard_privacy()?;
        if matches!(work, Work::Fetch) && lock(&self.live).network_held() {
            return Err(fail(
                5,
                "Network access is paused until the staged settings apply.",
            ));
        }
        self.allow_storage_work(work)
    }
    fn allow_storage_work(&self, work: Work) -> Result<()> {
        if let Some(reason) = lock(&self.database_recovery).clone() {
            return Err(fail(4, reason));
        }
        let state = self.resources.health();
        if !state.phase.allows(work) {
            return Err(fail(4, state.phase.message()));
        }
        Ok(())
    }
    pub fn probe_disk(&self) {
        if !self.read_only && self.resources.observe(&self.paths.data, &self.paths.cache) {
            if self.resources.health().phase == Pressure::ReadOnly {
                self.auto_read_epoch.fetch_add(1, Ordering::Release);
            }
            self.config_version.fetch_add(1, Ordering::Release);
        }
    }
    pub fn resume_storage(&self) -> Result<()> {
        if self.read_only {
            return Err(fail(2, "This profile was explicitly opened read-only."));
        }
        self.probe_disk();
        let _guard = lock(&self.write_gate);
        if self.paths.db.is_file() {
            Store::check_for_resume(&self.paths.db)?;
        }
        if !self.resources.resume() {
            return Err(fail(
                4,
                "At least 512 MiB of free space is required to resume writing after a storage failure.",
            ));
        }
        let result = Store::open(&self.paths.db).map_err(anyhow::Error::from);
        match result {
            Ok(db) => {
                let settings = self.settings();
                db.atomic(|db| {
                    Self::enforce_privacy(db, &settings)?;
                    Self::recompute_schedule(db, &settings)
                })?;
                self.startup_privacy_hold.store(false, Ordering::Release);
                *lock(&self.database_recovery) = None;
                self.config_version.fetch_add(1, Ordering::Release);
                Ok(())
            }
            Err(err) => {
                self.enter_database_recovery(&err);
                Err(err)
            }
        }
    }
    pub fn touched(&self) {
        self.last_user_activity.store(now(), Ordering::Relaxed);
    }
    pub fn save_ui_state(&self, value: &str) -> Result<()> {
        if self.read_only || self.in_recovery() || !self.settings().config.general.remember_ui {
            return Ok(());
        }
        self.allow_work(Work::Small)?;
        resources::write_state(&self.paths.state, value)?;
        Ok(())
    }
    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(crate) fn shutdown_flag(&self) -> Arc<AtomicBool> {
        self.stopping.clone()
    }
    pub fn cancel_fetch(&self) {
        self.cancel_fetch.store(true, Ordering::Release);
    }
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
    fn changed(&self) {
        self.version.fetch_add(1, Ordering::AcqRel);
    }
    pub fn settings(&self) -> ConfigSet {
        lock(&self.live).current().clone()
    }
    pub fn in_recovery(&self) -> bool {
        let live = lock(&self.live);
        live.is_recovery()
            || live.privacy_held()
            || self.startup_privacy_hold.load(Ordering::Acquire)
    }
    pub(crate) fn config_error(&self) -> Option<String> {
        let live = lock(&self.live);
        live.error().map(str::to_owned).or_else(|| {
            (live.privacy_held() || self.startup_privacy_hold.load(Ordering::Acquire)).then(|| {
                "Profile data is hidden until the stricter privacy policy can be applied.".into()
            })
        })
    }
    pub(crate) fn privacy_held(&self) -> bool {
        self.startup_privacy_hold.load(Ordering::Acquire) || lock(&self.live).privacy_held()
    }
    fn guard_privacy(&self) -> Result<()> {
        if self.privacy_held() {
            Err(fail(
                3,
                "Profile data is withheld until the privacy settings can be applied.",
            ))
        } else {
            Ok(())
        }
    }
    pub(crate) fn privacy_epoch(&self) -> u64 {
        self.privacy_epoch.load(Ordering::Acquire)
    }

    fn invalidate_private_jobs(&self) {
        self.auto_read_epoch.fetch_add(1, Ordering::Release);
        self.privacy_epoch.fetch_add(1, Ordering::AcqRel);
        self.jobs.invalidate_private_jobs();
        lock(&self.notices).clear();
        lock(&self.clicked).clear();
    }

    pub(crate) fn ui_configuration(&self) -> (ConfigSet, u64, bool, Option<String>) {
        let live = lock(&self.live);
        let privacy = live.privacy_held() || self.startup_privacy_hold.load(Ordering::Acquire);
        let recovery = if privacy || live.is_recovery() {
            Some(
                live.error()
                    .unwrap_or(
                        "Profile data is hidden until the stricter privacy policy can be applied.",
                    )
                    .to_owned(),
            )
        } else {
            None
        };
        (
            live.current().clone(),
            self.privacy_epoch(),
            privacy,
            recovery,
        )
    }

    pub(crate) fn settings_view(&self) -> (ConfigSet, u64, bool) {
        let live = lock(&self.live);
        (
            live.current().clone(),
            live.generation(),
            live.has_pending(),
        )
    }
    pub(crate) fn config_generation(&self) -> u64 {
        lock(&self.live).generation()
    }

    /// Snapshot effective policy and its cancellation epoch together. The UI
    /// still owns transient focus, selection and interaction eligibility.
    pub(crate) fn auto_mark_read_policy(&self) -> (u64, Option<Duration>) {
        let live = lock(&self.live);
        (
            self.auto_read_epoch.load(Ordering::Acquire),
            self.active_dwell_delay(&live),
        )
    }

    fn active_dwell_delay(&self, live: &LiveConfig) -> Option<Duration> {
        if self.read_only
            || self.stopping()
            || live.is_recovery()
            || live.privacy_held()
            || self.startup_privacy_hold.load(Ordering::Acquire)
            || self.allow_storage_work(Work::Small).is_err()
        {
            return None;
        }
        dwell_delay(live.current())
    }

    #[cfg(test)]
    pub(crate) fn config_pending(&self) -> bool {
        lock(&self.live).has_pending()
    }
    pub fn poll_config(&self) -> std::result::Result<bool, String> {
        // Watch independently of the SQLite writer so a restrictive candidate
        // can stop new dispatch while another operation holds that writer.
        let _reload = match self.reload_gate.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        };
        let (old, candidate, privacy_required) = {
            let mut live = lock(&self.live);
            let held = (live.network_held(), live.privacy_held());
            let observed = live.observe();
            if !held.0 && live.network_held() {
                self.cancel_fetch();
            }
            if !held.1 && live.privacy_held() {
                self.invalidate_private_jobs();
            }
            if held != (live.network_held(), live.privacy_held()) {
                self.config_version.fetch_add(1, Ordering::Release);
            }
            observed.map_err(|error| error.to_string())?;
            let Some(candidate) = live.ready_candidate().cloned() else {
                return Ok(false);
            };
            (
                live.current().clone(),
                candidate,
                live.needs_privacy_write(),
            )
        };
        let applied = self.apply_configuration(&old, &candidate, privacy_required);
        match applied {
            Ok(()) => Ok(true),
            Err(error) => {
                let text = format!(
                    "Settings not applied: {error}. The previous generation remains active; Perch will retry."
                );
                let mut live = lock(&self.live);
                if live.application_failed(text.clone()) {
                    Err(text)
                } else {
                    Ok(false)
                }
            }
        }
    }

    fn apply_configuration(
        &self,
        old: &ConfigSet,
        staged: &ConfigSet,
        privacy_required: bool,
    ) -> Result<()> {
        let _writer = if self.read_only {
            None
        } else {
            Some(match self.write_gate.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(fail(8, "the profile writer is busy"));
                }
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            })
        };
        let schedule_changed = old.config.refresh.interval != staged.config.refresh.interval;
        if self.read_only && self.paths.db.is_file() {
            if privacy_required {
                return Err(fail(
                    3,
                    "a writable reader must apply the stricter privacy policy",
                ));
            }
            if schedule_changed {
                return Err(fail(3, "a writable reader must apply the new schedule"));
            }
        }
        let logging_changed = old.config.logging.level != staged.config.logging.level
            || old.config.logging.json != staged.config.logging.json;
        let prepared_log = if logging_changed {
            #[cfg(test)]
            self.config_fault(ConfigApplyFault::Logging)?;
            let mut logging = lock(&self.logging);
            if logging.is_none()
                && self.logging_requested.load(Ordering::Acquire)
                && staged.config.logging.level != "off"
            {
                // Repair an unavailable writer using only the already-active
                // policy. The staged filter is not installed until commit.
                let (control, worker) =
                    crate::logging::Control::activate(&self.paths.logs, &old.config.logging)
                        .ok_or_else(|| fail(3, "the log destination is unavailable"))?;
                *logging = Some(control);
                *lock(&self.late_log_guard) = Some(worker);
            }
            logging
                .as_ref()
                .map(|control| control.prepare(&staged.config.logging))
                .transpose()
                .map_err(|_| fail(3, "the log destination is unavailable"))?
        } else {
            None
        };

        let admission_changed = old.config.refresh.concurrency != staged.config.refresh.concurrency
            || old.config.refresh.per_host != staged.config.refresh.per_host
            || old.config.refresh.host_interval != staged.config.refresh.host_interval;
        let prepared_admission = admission_changed.then(|| build_admission(staged));

        // Policy and deadline persistence must either both commit or both roll
        // back. The candidate is not visible to UI, CLI or HTTP in between.
        if !self.read_only && self.paths.db.is_file() {
            #[cfg(test)]
            self.config_fault(ConfigApplyFault::Capacity)?;
            let db = self.open_writer().map_err(|error| {
                fail(
                    error_code(&error),
                    format!(
                        "cannot open the profile writer (category {})",
                        error_code(&error)
                    ),
                )
            })?;
            db.atomic(|db| {
                Self::enforce_privacy(db, staged)?;
                #[cfg(test)]
                self.config_fault(ConfigApplyFault::Privacy)?;
                if schedule_changed {
                    Self::recompute_schedule(db, staged)?;
                }
                #[cfg(test)]
                self.config_fault(ConfigApplyFault::Schedule)?;
                self.confirm_candidate_on_disk()?;
                #[cfg(test)]
                self.config_fault(ConfigApplyFault::Commit)?;
                Ok::<_, anyhow::Error>(())
            })?;
        } else {
            self.confirm_candidate_on_disk()?;
        }
        // All remaining changes are infallible. Hold the active-settings lock
        // so consumers get matching configuration and admission policy.
        let mut live = lock(&self.live);
        if let Some(admission) = prepared_admission {
            *lock(&self.admit) = admission;
        }
        if let Some(policy) = prepared_log
            && let Some(control) = lock(&self.logging).as_ref()
        {
            control.apply(policy);
        }
        let activated = live.activate_candidate();
        if activated && dwell_delay(old) != dwell_delay(live.current()) {
            self.auto_read_epoch.fetch_add(1, Ordering::Release);
        }
        self.startup_privacy_hold.store(false, Ordering::Release);
        if !self.read_only {
            self.privacy_checked_generation
                .store(live.generation().saturating_add(1), Ordering::Release);
        }
        debug_assert!(
            activated,
            "the reload gate serializes candidate publication"
        );
        self.config_version.fetch_add(1, Ordering::Release);
        self.changed();
        Ok(())
    }

    fn confirm_candidate_on_disk(&self) -> Result<()> {
        if lock(&self.live).candidate_still_on_disk().unwrap_or(false) {
            Ok(())
        } else {
            Err(fail(
                3,
                "the configuration files changed during application",
            ))
        }
    }

    #[cfg(test)]
    fn config_fault(&self, phase: ConfigApplyFault) -> Result<()> {
        let mut pending = lock(&self.reload_fault);
        if pending.as_ref() == Some(&phase) {
            pending.take();
            let reason = match phase {
                ConfigApplyFault::Capacity => "simulated SQLite capacity failure",
                ConfigApplyFault::Privacy => "simulated privacy transaction failure",
                ConfigApplyFault::Schedule => "simulated schedule transaction failure",
                ConfigApplyFault::Commit => "simulated WAL commit failure",
                ConfigApplyFault::Logging => "simulated log preflight failure",
            };
            return Err(fail(4, reason));
        }
        Ok(())
    }

    pub fn config_version(&self) -> u64 {
        self.config_version.load(Ordering::Acquire)
    }
    fn admission(&self) -> Arc<Admission> {
        lock(&self.admit).clone()
    }
    pub fn init_file_logging(&self) -> Option<tracing_appender::non_blocking::WorkerGuard> {
        self.logging_requested.store(true, Ordering::Release);
        let (control, guard) =
            crate::logging::Control::activate(&self.paths.logs, &self.settings().config.logging)?;
        *lock(&self.logging) = Some(control);
        Some(guard)
    }

    fn recompute_schedule(db: &Store, settings: &ConfigSet) -> Result<()> {
        let at = now();
        db.reconcile_schedules(|mut feed| {
            if !feed_schedule::reconcile(&mut feed, settings, at) {
                return None;
            }
            Some((
                feed.next_fetch,
                feed.settings
                    .get(feed_schedule::REASON)
                    .and_then(Value::as_str)
                    .expect("schedule reconciliation sets a reason")
                    .to_owned(),
                feed.settings
                    .get(feed_schedule::LEGACY)
                    .and_then(Value::as_i64),
            ))
        })?;
        Ok(())
    }

    pub fn ensure_database(&self) -> Result<()> {
        let _guard = lock(&self.write_gate);
        let startup = perch_app::probe::span("startup_db");
        let observer =
            perch_app::probe::active().then_some(perch_app::probe::mark as fn(&'static str));
        let settings = self.settings();
        let result = (|| {
            let db = self.open_writer_with_probe(observer)?;
            db.atomic(|db| {
                {
                    let _scope = perch_app::probe::span("startup_privacy_reconcile");
                    Self::enforce_privacy(db, &settings)?;
                }
                {
                    let _scope = perch_app::probe::span("startup_schedule_reconcile");
                    Self::recompute_schedule(db, &settings)?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })();
        if result.is_err() && self.paths.db.is_file() {
            let unsafe_view = Store::reader(&self.paths.db)
                .and_then(|db| Self::privacy_cleanup_required(&db, &settings))
                .unwrap_or(true);
            if unsafe_view {
                let _live = lock(&self.live);
                self.raise_startup_privacy_hold();
            }
        } else if result.is_ok() {
            self.startup_privacy_hold.store(false, Ordering::Release);
            self.privacy_checked_generation.store(
                self.config_generation().saturating_add(1),
                Ordering::Release,
            );
        }
        drop(startup);
        result
    }

    fn privacy_cleanup_required(db: &Store, settings: &ConfigSet) -> storage::Result<bool> {
        Ok(db.retained_auth_profiles()?.iter().any(|id| {
            settings
                .config
                .auth
                .get(id)
                .is_none_or(|auth| !auth.store_content)
        }))
    }

    fn enforce_privacy(db: &Store, settings: &ConfigSet) -> Result<()> {
        db.atomic(|db| {
            for mut feed in db.authenticated_feeds()? {
                let permitted = feed
                    .auth
                    .as_ref()
                    .and_then(|id| settings.config.auth.get(id))
                    .is_some_and(|auth| auth.store_content)
                    && feed
                        .settings
                        .get("persist_content_override")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                if feed
                    .settings
                    .get("persist_content")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    != permitted
                {
                    feed.settings["persist_content"] = json!(permitted);
                    feed.etag = None;
                    feed.last_modified = None;
                    db.save_feed(&feed)?;
                }
            }
            Ok(())
        })
    }

    fn open_writer(&self) -> Result<Store> {
        self.open_writer_with_probe(None)
    }

    fn open_writer_with_probe(&self, mark: Option<fn(&'static str)>) -> Result<Store> {
        if self.read_only {
            return Err(fail(2, "This profile was opened read-only."));
        }
        self.allow_storage_work(Work::Small)?;
        fs::create_dir_all(&self.paths.data)?;
        Ok(match mark {
            Some(mark) => Store::open_observed(&self.paths.db, mark)?,
            None => Store::open(&self.paths.db)?,
        })
    }

    fn profile_reader(&self) -> Result<Store> {
        self.guard_privacy()?;
        if !self.paths.db.exists() && !self.read_only && !self.in_recovery() {
            self.ensure_database()?;
        }
        if !self.paths.db.exists() {
            return Err(fail(4, "No profile database exists."));
        }
        let db = Store::reader(&self.paths.db)?;
        self.confirm_existing_privacy(&db)?;
        Ok(db)
    }

    pub fn read<T>(&self, operation: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        let privacy_epoch = self.privacy_epoch();
        let db = self.profile_reader()?;
        let result = operation(&db)?;
        self.with_privacy_permission(privacy_epoch, |_| Ok(result))
    }

    fn raise_startup_privacy_hold(&self) {
        if !self.startup_privacy_hold.swap(true, Ordering::AcqRel) {
            self.invalidate_private_jobs();
            self.config_version.fetch_add(1, Ordering::Release);
        }
    }

    fn confirm_existing_privacy(&self, db: &Store) -> Result<()> {
        let live = lock(&self.live);
        let generation = live.generation().saturating_add(1);
        if self.privacy_checked_generation.load(Ordering::Acquire) != generation {
            if Self::privacy_cleanup_required(db, live.current())? {
                self.raise_startup_privacy_hold();
                return Err(fail(
                    3,
                    "A writable reader must remove content excluded by the current privacy settings.",
                ));
            }
            self.privacy_checked_generation
                .store(generation, Ordering::Release);
        }
        Ok(())
    }

    pub fn plan<T>(&self, operation: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        self.read(operation)
    }

    pub fn write<T>(&self, operation: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        let guard = lock(&self.write_gate);
        let result = self.with_writer(&guard, operation)?;
        self.changed();
        Ok(result)
    }

    // Keep admission, privacy checks and durable error handling identical for
    // manual and conditional mutations. Only the caller knows whether a
    // successful transaction actually advances the visible generation.
    fn with_writer<T>(
        &self,
        _writer: &MutexGuard<'_, ()>,
        operation: impl FnOnce(&Store) -> Result<T>,
    ) -> Result<T> {
        self.guard_privacy()?;
        let result = self.open_writer().and_then(|db| {
            self.confirm_existing_privacy(&db)?;
            operation(&db)
        });
        match result {
            Ok(result) => Ok(result),
            Err(error) => {
                if error
                    .downcast_ref::<storage::Error>()
                    .is_some_and(storage::Error::is_space_pressure)
                    || error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::StorageFull)
                {
                    self.resources.failed_write(&self.paths.cache);
                    self.auto_read_epoch.fetch_add(1, Ordering::Release);
                    self.config_version.fetch_add(1, Ordering::Release);
                } else if error
                    .downcast_ref::<storage::Error>()
                    .is_some_and(storage::Error::is_durability_failure)
                {
                    self.enter_database_recovery(&error);
                }
                Err(error)
            }
        }
    }

    /// Handle a forwarded command without allowing a synchronized listing to
    /// materialize arbitrary profile data inside the terminal reader.
    pub(crate) fn execute_ipc(
        &self,
        command: Command,
        format: Format,
        read_only: bool,
    ) -> Result<Output> {
        match command {
            Command::Search(args) | Command::Article(ArticleCmd::List(args)) => {
                self.search_with_budget(args, format, None, true)
            }
            other => self.execute(other, format, true, read_only),
        }
    }

    pub fn execute(
        &self,
        command: Command,
        format: Format,
        non_interactive: bool,
        read_only: bool,
    ) -> Result<Output> {
        if command.changes_profile() && (read_only || self.read_only) {
            return Err(fail(
                2,
                "That operation is not available in read-only mode.",
            ));
        }
        match command {
            Command::Config(command) => return self.config(command, format, non_interactive),
            Command::Doctor => return self.doctor(format),
            Command::Job(command) => {
                if matches!(&command, crate::cli::JobCmd::Result { .. }) {
                    // Take the active policy lock through delivery. Once a
                    // stricter candidate is staged, old results must not slip
                    // through the hold or remain readable after commit.
                    let live = lock(&self.live);
                    if live.privacy_held() || self.startup_privacy_hold.load(Ordering::Acquire) {
                        return Err(fail(
                            3,
                            "Profile data is withheld until the privacy settings can be applied.",
                        ));
                    }
                    return self.jobs.command(command, format, self.privacy_epoch());
                }
                return self.jobs.command(command, format, self.privacy_epoch());
            }
            Command::Feed(FeedCmd::Authenticate { id, device }) => {
                self.authorize(&id, device, non_interactive)?;
                return render(format, json!({"authorized":id}));
            }
            Command::Backup(BackupCmd::List) => return self.backup_list(format),
            Command::Tui | Command::Completions { .. } => bail!("Not a profile command."),
            _ => {}
        }
        if self.privacy_held()
            && command.changes_profile()
            && !matches!(&command, Command::Database(DatabaseCmd::Resume))
        {
            self.guard_privacy()?;
        }
        if self.in_recovery()
            && let Some(message) = self.config_error()
            && command.changes_profile()
            && !matches!(
                &command,
                Command::Backup(BackupCmd::Restore { .. }) | Command::Database(DatabaseCmd::Resume)
            )
        {
            return Err(fail(
                3,
                format!("Configuration is invalid. Profile mutation is disabled.\n{message}"),
            ));
        }
        match command {
            Command::Feed(command) => self.feed(command, format),
            Command::Article(command) => self.article(command, format),
            Command::Search(args) => self.search(args, format),
            Command::Unread => render(format, json!({"unread":self.read(|db| Ok(db.unread()?))?})),
            Command::Update(args) => {
                if args.background {
                    return Err(fail(
                        8,
                        "Background jobs require a running terminal reader for this profile.",
                    ));
                }
                let scope = args
                    .feed
                    .map_or(if args.all { Scope::All } else { Scope::Due }, Scope::One);
                let mut report = self.refresh(scope, args.force)?;
                let code = report.iter().fold((false, 0), |(ok, worst), r| {
                    (ok || r.code == 0, worst.max(r.code))
                });
                let mut out = render(
                    format,
                    json!(
                        report
                            .drain(..)
                            .map(RefreshReport::into_json)
                            .collect::<Vec<_>>()
                    ),
                )?;
                out.code = match code {
                    (true, 1..=u8::MAX) => 7,
                    (_, failed) => failed,
                };
                Ok(out)
            }
            Command::Import(args) => self.import(args, format),
            Command::Export { path } => self.export(path),
            Command::Rule(command) => self.rule(command, format, None),
            Command::Backup(command) => self.backup(command, format),
            Command::Database(command) => self.database(command, format),
            _ => unreachable!("handled above"),
        }
    }

    fn doctor(&self, format: Format) -> Result<Output> {
        let (error, generation, pending, privacy) = {
            let live = lock(&self.live);
            let privacy = live.privacy_held() || self.startup_privacy_hold.load(Ordering::Acquire);
            let error = live.error().map(str::to_owned).or_else(|| {
                privacy.then(|| {
                    "Profile data is hidden until the stricter privacy policy can be applied."
                        .into()
                })
            });
            (error, live.generation(), live.has_pending(), privacy)
        };
        render(
            format,
            json!({
              "name":"Perch","version":env!("CARGO_PKG_VERSION"),
              "platform":format!("{}-{}",std::env::consts::OS,std::env::consts::ARCH),
              "config_directory":self.paths.config,
              "database_exists":self.paths.db.exists(),
            "disk":self.resources.health(),"storage_recovery":self.storage_recovery(),
              "configuration_error":error,
              "configuration_generation":generation,
              "configuration_pending":pending,
              "configuration_privacy_hold":privacy,
              "features":{
                "desktop_notifications":cfg!(feature="desktop-notifications"),
                "inline_images":cfg!(feature="inline-images"),
                "syntax_highlighting":cfg!(feature="syntax-highlighting"),
                "system_keyring":cfg!(feature="system-keyring")
              }
            }),
        )
    }

    fn config(&self, command: ConfigCmd, format: Format, non_interactive: bool) -> Result<Output> {
        match command {
            ConfigCmd::Init { full } => {
                config::init(&self.paths.config, full).map_err(ConfigIssue::from_error)?;
                render(format, json!({"initialized":true}))
            }
            ConfigCmd::Show {
                effective,
                defaults,
                diff,
            } => {
                if defaults {
                    return Ok(raw(config::defaults().map_err(ConfigIssue::from_error)?));
                }
                let settings = &self.settings().config;
                if diff {
                    return Ok(raw(settings.diff().map_err(ConfigIssue::from_error)?));
                }
                if effective {
                    return Ok(raw(
                        toml::to_string_pretty(settings).map_err(ConfigIssue::from_error)?
                    ));
                }
                let config_file = self.paths.config.join("config.toml");
                ConfigSet::load(&self.paths.config).map_err(ConfigIssue::from_error)?;
                Ok(raw(if config_file.is_file() {
                    fs::read_to_string(config_file)?
                } else {
                    String::new()
                }))
            }
            ConfigCmd::Validate => {
                ConfigSet::load(&self.paths.config).map_err(ConfigIssue::from_error)?;
                render(format, json!({"valid":true}))
            }
            ConfigCmd::Schema => Ok(raw(serde_json::to_string_pretty(&config::schema())?)),
            ConfigCmd::Edit { file } => {
                if non_interactive {
                    return Err(fail(
                        2,
                        "Configuration editing requires an interactive terminal.",
                    ));
                }
                let editor = std::env::var_os("VISUAL")
                    .or_else(|| std::env::var_os("EDITOR"))
                    .unwrap_or_else(|| {
                        if cfg!(windows) {
                            "notepad.exe".into()
                        } else {
                            "vi".into()
                        }
                    });
                let path = self.paths.config.join(file.name());
                config::edit_with(&self.paths.config, file.name(), |staged| {
                    let status = std::process::Command::new(editor).arg(staged).status()?;
                    if status.success() {
                        Ok(())
                    } else {
                        Err(std::io::Error::other("Editor did not save successfully."))
                    }
                })
                .map_err(ConfigIssue::from_error)?;
                render(format, json!({"edited":true,"path":path}))
            }
        }
    }

    // Discovery is read-only. The commit path must independently validate the
    // URL, candidate and current transport policy after the user edits placement.
    pub(crate) fn discover_subscription(
        &self,
        url: String,
        auth: Option<String>,
    ) -> Result<Vec<String>> {
        let settings = self.settings();
        if perch_core::subscription_url(&url).is_none() || looks_secret(&url) {
            return Err(fail(2, "Expected a public-form HTTP or HTTPS URL."));
        }
        if auth
            .as_ref()
            .is_some_and(|id| !settings.config.auth.contains_key(id))
        {
            return Err(fail(3, "That authentication profile does not exist."));
        }
        if settings.config.general.offline {
            return Ok(Vec::new());
        }
        let feed = Feed {
            url,
            auth,
            ..Feed::default()
        };
        let (result, _) = self.fetch_once(&feed, true, false)?;
        if result.feed.is_some() {
            return Ok(Vec::new());
        }
        let choices: Vec<_> = result
            .candidates
            .into_iter()
            .filter(|c| !looks_secret(&c.url))
            .map(|c| c.url)
            .collect();
        if choices.is_empty() {
            return Err(fail(
                if result.status == 401 { 6 } else { 5 },
                format!("No usable feed (HTTP {}).", result.status),
            ));
        }
        Ok(choices)
    }
    fn feed(&self, command: FeedCmd, format: Format) -> Result<Output> {
        match command {
            FeedCmd::Add {
                url,
                title,
                folder,
                auth,
                offline,
                candidate,
                expected_candidate,
            } => {
                let explicit_folder = folder.is_some();
                let offline = offline || self.settings().config.general.offline;
                let mut feed = Feed {
                    url,
                    title: title.unwrap_or_default(),
                    folder: folder.unwrap_or_default(),
                    auth,
                    ..Feed::default()
                };
                if perch_core::subscription_url(&feed.url).is_none() || looks_secret(&feed.url) {
                    return Err(fail(
                        2,
                        "Expected a public-form HTTP or HTTPS URL. Use an authentication profile URL reference for protected URLs.",
                    ));
                }
                if let Some(auth) = &feed.auth
                    && !self.settings().config.auth.contains_key(auth)
                {
                    return Err(fail(3, "That authentication profile does not exist."));
                }
                if offline {
                    if expected_candidate.is_some() {
                        return Err(fail(7, "Cannot verify the selected feed while offline."));
                    }
                    self.persistable_feed(&mut feed);
                    feed_schedule::reconcile(&mut feed, &self.settings(), now());
                    let id = self.write(|db| {
                        Ok(if explicit_folder {
                            db.add_feed_at(&feed)?
                        } else {
                            db.add_feed(&feed)?
                        })
                    })?;
                    return render(format, json!({"id":id,"queued":true}));
                }
                let (mut response, mut policy) = self.fetch_once(&feed, true, false)?;
                response
                    .candidates
                    .retain(|candidate| !looks_secret(&candidate.url));
                if let Some(expected) = expected_candidate {
                    let selected = candidate
                        .and_then(|i| i.checked_sub(1))
                        .and_then(|i| response.candidates.get(i));
                    if response.feed.is_some() || selected.is_none_or(|item| item.url != expected) {
                        return Err(fail(7, "Feed choices changed. Discover feeds again."));
                    }
                    if let Some(url) = perch_core::subscription_url(&expected)
                        && self.read(|db| {
                            Ok(db
                                .feeds()?
                                .iter()
                                .any(|f| !f.archived && f.url == url && f.auth == feed.auth))
                        })?
                    {
                        return Err(fail(
                            7,
                            "Already subscribed. Use ff to find the subscription.",
                        ));
                    }
                }
                if !response.candidates.is_empty() && response.feed.is_none() {
                    match candidate {
                        Some(index) if index > 0 && index <= response.candidates.len() => {
                            feed.url = response.candidates[index - 1].url.clone();
                            feed.settings["untrusted"] = json!(true);
                            (response, policy) = self.fetch_once(&feed, true, true)?;
                        }
                        Some(_) => return Err(fail(2, "That candidate number does not exist.")),
                        None => {
                            return render(
                                format,
                                json!(response.candidates.into_iter().enumerate().map(|(i,c)|
              json!({"candidate":i+1,"title":c.title,"url":c.url})).collect::<Vec<_>>()),
                            );
                        }
                    }
                }
                if response.feed.is_none() {
                    return Err(fail(
                        if response.status == 401 { 6 } else { 5 },
                        format!("No usable feed (HTTP {}).", response.status),
                    ));
                }
                self.persistable_feed(&mut feed);
                let at = now();
                let id = self.write(|db| {
                    if feed_schedule::transport_policy(&self.settings(),&feed)!=policy {
                        return Err(fail(7,"Transport or authentication settings changed while validating the subscription; try again."));
                    }
                    Ok(if explicit_folder{db.add_feed_at(&feed)?}else{db.add_feed(&feed)?})
                })?;
                let mut saved = self.read(|db| Ok(db.feed(id)?))?;
                let report = self.accept_timed(&mut saved, response, at, 0, false, policy)?;
                render(format, report.into_json())
            }
            FeedCmd::List { archived } => {
                let settings = self.settings();
                let rows = self
                    .read(|db| Ok(db.feeds()?))?
                    .into_iter()
                    .filter(|feed| archived || !feed.archived)
                    .map(|feed| display_feed(feed, &settings))
                    .collect::<Result<Vec<_>>>()?;
                render(format, json!(rows))
            }
            FeedCmd::Show { id, history } => {
                if history {
                    let rows = self
                        .read(|db| Ok(db.history(id)?))?
                        .into_iter()
                        .map(|f| Ok(convert_dates(serde_json::to_value(f)?, &["at"])))
                        .collect::<Result<Vec<_>>>()?;
                    return render(format, json!(rows));
                }
                let settings = self.settings();
                render(
                    format,
                    display_feed(self.read(|db| Ok(db.feed(id)?))?, &settings)?,
                )
            }
            FeedCmd::Edit {
                id,
                url,
                title,
                folder,
                pinned,
                auth,
                settings,
            } => {
                self.write(|db| {
                    let mut feed = db.feed(id)?;
                    let previous = feed.clone();
                    let config = self.settings();
                    if let Some(value) = url {
                        feed.url = perch_core::subscription_url(&value)
                            .filter(|url| !looks_secret(url))
                            .ok_or_else(|| fail(2,"Expected a public-form HTTP or HTTPS URL. Use an authentication profile URL reference for protected URLs."))?;
                    }
                    if let Some(value) = title { feed.title = value; }
                    if let Some(value) = folder { feed.folder = value; }
                    if let Some(value) = pinned { feed.pinned = value; }
                    if let Some(value) = auth {
                        if !value.is_empty() && !config.config.auth.contains_key(&value) {
                            return Err(fail(3, "That authentication profile does not exist."));
                        }
                        feed.auth=(!value.is_empty()).then_some(value);
                    }
                    for field in settings {
                        feed_validation::edit(&mut feed,&field)?;
                    }
                    if feed.url != previous.url || feed.auth != previous.auth {
                        feed_schedule::reset_endpoint(&mut feed);
                    }
                    if feed_schedule::transport_changed(&previous,&feed) {
                        feed.etag=None;
                        feed.last_modified=None;
                        feed.settings["transport_generation"]=json!(previous.settings.get("transport_generation")
                            .and_then(Value::as_u64).unwrap_or_default().saturating_add(1));
                    }
                    self.persistable_feed(&mut feed);
                    feed_schedule::reconcile(&mut feed,&config,now());
                    let mut dispatch=lock(&self.feed_dispatch);
                    db.save_feed(&feed)?;
                    if feed_schedule::transport_changed(&previous,&feed)
                        || feed.settings.get("interval")!=previous.settings.get("interval")
                    {
                        dispatch.changed(id);
                    }
                    Ok(())
                })?;
                render(format, json!({"id":id,"updated":true}))
            }
            FeedCmd::ApplyMove { id } => {
                let url = self.write(|db| {
                    let mut feed = db.feed(id)?;
                    if feed.auth.is_some() || feed.archived {
                        return Err(fail(
                            2,
                            "Only active unauthenticated subscriptions can apply a move proposal.",
                        ));
                    }
                    let url = feed
                        .settings
                        .get("pending_move")
                        .and_then(Value::as_str)
                        .and_then(perch_core::subscription_url)
                        .filter(|url| {
                            !looks_secret(url)
                                && !(feed.url.starts_with("https://")
                                    && !url.starts_with("https://"))
                        })
                        .ok_or_else(|| fail(2, "No verified permanent move is pending."))?;
                    if db
                        .feeds()?
                        .iter()
                        .any(|other| other.id != id && other.url == url && other.auth.is_none())
                    {
                        return Err(fail(
                            2,
                            "There is already a subscription at the proposed address.",
                        ));
                    }
                    if !feed_schedule::same_origin(&feed.url, &url) {
                        feed.settings["untrusted"] = json!(true);
                    }
                    feed.url = url.clone();
                    feed.etag = None;
                    feed.last_modified = None;
                    feed.settings
                        .as_object_mut()
                        .expect("setting object")
                        .remove("pending_move");
                    feed_schedule::reconcile(&mut feed, &self.settings(), now());
                    let mut dispatch = lock(&self.feed_dispatch);
                    db.save_feed(&feed)?;
                    dispatch.changed(id);
                    Ok(url)
                })?;
                render(format, json!({"id":id,"url":url,"moved":true}))
            }
            FeedCmd::Remove { id, permanent, yes } => {
                if permanent && !yes {
                    return Err(fail(2, "Permanent removal requires --yes."));
                }
                self.write(|db| {
                    let mut dispatch = lock(&self.feed_dispatch);
                    db.remove_feed(id, permanent)?;
                    dispatch.changed(id);
                    Ok(())
                })?;
                render(
                    format,
                    json!({"id":id,"removed":true,"permanent":permanent}),
                )
            }
            FeedCmd::Authenticate { .. } => unreachable!("handled without the database"),
            FeedCmd::Pause { id } => self.set_feed_status(id, true, format),
            FeedCmd::Resume { id } => self.set_feed_status(id, false, format),
            FeedCmd::Folder {
                command: FolderCmd::List,
            } => render(format, json!(self.read(|db| Ok(db.folders()?))?)),
            FeedCmd::Folder {
                command: FolderCmd::Rename { path, new_path },
            } => {
                self.write(|db| Ok(db.rename_folder(&path, &new_path)?))?;
                render(format, json!({"path":new_path}))
            }
            FeedCmd::Folder {
                command: FolderCmd::Remove { path, unfile },
            } => {
                self.write(|db| Ok(db.remove_folder(&path, unfile)?))?;
                render(format, json!({"removed":true}))
            }
        }
    }

    fn set_feed_status(&self, id: i64, paused: bool, format: Format) -> Result<Output> {
        self.write(|db| {
            let mut feed = db.feed(id)?;
            if paused {
                feed.paused = true;
            } else {
                feed_schedule::resume(&mut feed);
            }
            feed_schedule::reconcile(&mut feed, &self.settings(), now());
            let mut dispatch = lock(&self.feed_dispatch);
            db.save_feed(&feed)?;
            dispatch.changed(id);
            Ok(())
        })?;
        render(format, json!({"id":id,"paused":paused}))
    }

    pub fn search_options(&self, expression: String) -> SearchOptions {
        let saved = self
            .settings()
            .searches
            .into_iter()
            .map(|s| (s.id, s.query))
            .collect();
        SearchOptions {
            search: expression,
            saved,
            now: now(),
            timezone: self.settings().config.ui.datetime.timezone,
            ..SearchOptions::default()
        }
    }

    fn search(&self, args: SearchArgs, format: Format) -> Result<Output> {
        self.search_observed(args, format, None)
    }

    fn search_observed(
        &self,
        args: SearchArgs,
        format: Format,
        work: Option<&crate::jobs::Progress>,
    ) -> Result<Output> {
        self.search_with_budget(args, format, work, false)
    }

    fn search_with_budget(
        &self,
        args: SearchArgs,
        format: Format,
        work: Option<&crate::jobs::Progress>,
        ipc: bool,
    ) -> Result<Output> {
        const IPC_LIST_ROWS: usize = 10_000;
        const IPC_LIST_BYTES: usize = 4 * 1024 * 1024;
        let settings = self.settings();
        let articles = &settings.config.ui.articles;
        let saved = args
            .expression
            .strip_prefix("search:")
            .and_then(|id| settings.searches.iter().find(|s| s.id == id));
        let options = SearchOptions {
            sort: saved
                .and_then(|s| s.sort.clone())
                .unwrap_or_else(|| articles.sort.clone()),
            ascending: saved
                .and_then(|s| s.order.as_deref())
                .unwrap_or(&articles.order)
                == "asc",
            feed_id: args.feed,
            folder: args.folder,
            unread: args.unread,
            limit: args.limit,
            ..self.search_options(args.expression)
        };
        perch_core::Query::parse_with(&options.search, &options.saved)
            .map_err(|e| fail(2, e.to_string()))?;
        if args.count
            && options.search.trim().is_empty()
            && options.feed_id.is_none()
            && options.folder.is_none()
            && options.unread
        {
            let total = self.read(|db| Ok(db.unread()?.max(0) as usize))?;
            return render(
                format,
                json!({"count":options.limit.map_or(total,|limit|total.min(limit))}),
            );
        }
        if args.count {
            let count = self.read(|db| match work {
                Some(work) => Ok(db.query_count_with_cancel(&options, work.cancel.clone())?),
                None => Ok(db.query_count(&options)?),
            })?;
            return render(format, json!({"count":count}));
        }
        let list = self.read(|db| {
            if ipc {
                return db.list_bounded(&options, IPC_LIST_ROWS, IPC_LIST_BYTES).map_err(|error| {
                    if matches!(error, storage::Error::ListBudgetExceeded) {
                        fail(2, format!("Listing exceeds the running reader's {IPC_LIST_ROWS}-row or 4 MiB metadata limit. Narrow the search, use a smaller --limit, or use --count."))
                    } else {
                        error.into()
                    }
                });
            }
            match work {
                Some(work) => Ok(db.list_with_cancel(&options, work.cancel.clone())?),
                None => Ok(db.list(&options)?),
            }
        })?;
        let rows = list
            .into_iter()
            .map(|a| {
                if matches!(format, Format::Table | Format::Plain) {
                    Ok(visible_fields(
                        &display_article(a, false)?,
                        &[
                            "id", "time", "title", "feed_id", "unread", "starred", "score",
                        ],
                    ))
                } else {
                    display_article(a, false)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        render(format, Value::Array(rows))
    }

    fn article(&self, command: ArticleCmd, format: Format) -> Result<Output> {
        let (ids, change) = match command {
            ArticleCmd::List(args) => return self.search(args, format),
            ArticleCmd::Batch(args) => {
                use crate::cli::BatchKind as K;
                let change = match args.kind {
                    K::Read => Change::Read(true),
                    K::Unread => Change::Read(false),
                    K::Star => Change::Star(true),
                    K::Unstar => Change::Star(false),
                    K::Later => Change::Later(true),
                    K::Unlater => Change::Later(false),
                    K::Hide => Change::Hide(true),
                    K::Unhide => Change::Hide(false),
                    K::HideRead => Change::HideRead,
                };
                if args.ids.len() > 1024 {
                    self.allow_work(Work::Large)?;
                }
                if args.dry_run {
                    let plan = self.plan(|db| Ok(db.plan_change(&args.ids, &change, now())?))?;
                    return render(
                        format,
                        json!({"selected":plan.selected,"changed":plan.changed,"undoable":plan.fits_undo(),"estimated_undo_bytes":plan.undo_bytes,"undo_limit":plan.undo_limit}),
                    );
                }
                let n = if args.without_undo {
                    if !args.yes {
                        return Err(fail(2, "Continuing without Undo requires --yes."));
                    }
                    self.write(|db| Ok(db.change_untracked(&args.ids, &change, now())?))?
                } else {
                    self.change(&args.ids, change)?
                };
                return render(format, json!({"changed":n,"tracked":!args.without_undo}));
            }
            ArticleCmd::Show {
                id,
                mark_read,
                sources,
            } => {
                if mark_read {
                    self.change(&[id], Change::Open)?;
                }
                if sources {
                    let rows = self
                        .read(|db| Ok(db.entries(id)?))?
                        .into_iter()
                        .map(|e| Ok(convert_dates(serde_json::to_value(e)?, &["published"])))
                        .collect::<Result<Vec<_>>>()?;
                    return render(format, json!(rows));
                }
                return render(
                    format,
                    display_article(self.read(|db| Ok(db.article(id)?))?, true)?,
                );
            }
            ArticleCmd::Read(a) => (a.ids, Change::Read(true)),
            ArticleCmd::Unread(a) => (a.ids, Change::Read(false)),
            ArticleCmd::Star(a) => (a.ids, Change::Star(!a.off)),
            ArticleCmd::Later(a) => (a.ids, Change::Later(!a.off)),
            ArticleCmd::Hide(a) => (a.ids, Change::Hide(!a.off)),
            ArticleCmd::Acknowledge(a) => (a.ids, Change::Acknowledge),
            ArticleCmd::Tag { ids, tag, remove } => (
                ids,
                if remove {
                    Change::RemoveTag(tag)
                } else {
                    Change::AddTag(tag)
                },
            ),
            ArticleCmd::Delete { ids, forget, yes } => {
                if !yes {
                    return Err(fail(2, "Deletion requires --yes."));
                }
                return render(
                    format,
                    json!({"deleted":self.write(|db| Ok(db.delete(&ids,forget)?))?}),
                );
            }
            ArticleCmd::Undo => {
                return render(format, json!({"changed":self.write(|db|Ok(db.undo()?))?}));
            }
            ArticleCmd::Redo => {
                return render(format, json!({"changed":self.write(|db|Ok(db.redo()?))?}));
            }
            ArticleCmd::Source { entry_id, separate } => {
                return self.write(|db| {
                    if separate {
                        render(format, json!({"article_id":db.separate(entry_id)?}))
                    } else {
                        db.choose_source(entry_id)?;
                        render(format, json!({"entry_id":entry_id}))
                    }
                });
            }
        };
        render(format, json!({"changed":self.change(&ids,change)?}))
    }

    pub fn change(&self, ids: &[i64], action: Change) -> Result<usize> {
        self.write(|db| Ok(db.change(ids, &action, now())?))
    }

    /// Return the exact generation transition and sparse count decrement only
    /// for a committed delayed read. Stale work must not dirty the UI caches.
    pub(crate) fn auto_mark_read(
        &self,
        id: i64,
        read_epoch: i64,
        policy_epoch: u64,
        delay_ms: u64,
        cancel: Arc<AtomicBool>,
    ) -> Result<Option<(u64, u64, storage::UnreadCounts)>> {
        let authorize = || {
            let live = lock(&self.live);
            if self.active_dwell_delay(&live) != Some(Duration::from_millis(delay_ms))
                || self.auto_read_epoch.load(Ordering::Acquire) != policy_epoch
                || !self.focused.load(Ordering::Acquire)
                || cancel.load(Ordering::Acquire)
            {
                return None;
            }
            // No policy publication between the final check and SQLite commit.
            Some(live)
        };
        if authorize().is_none() {
            return Ok(None);
        }
        let guard = lock(&self.write_gate);
        if authorize().is_none() {
            return Ok(None);
        }
        let before = self.version();
        let changed = self.with_writer(&guard, |db| {
            Ok(db.auto_mark_read(id, read_epoch, now(), authorize)?)
        })?;
        Ok(changed.map(|impact| {
            self.changed();
            (before, self.version(), impact)
        }))
    }

    fn import(&self, args: ImportArgs, format: Format) -> Result<Output> {
        self.import_observed(args, format, None)
    }

    fn import_observed(
        &self,
        args: ImportArgs,
        format: Format,
        work: Option<&crate::jobs::Progress>,
    ) -> Result<Output> {
        let bytes = Self::read_import_contents(&args.path, work)?;
        self.import_contents(&bytes, args.dry_run, format, work, None)
    }

    pub(crate) fn read_import_contents(
        path: &std::path::Path,
        work: Option<&crate::jobs::Progress>,
    ) -> Result<Vec<u8>> {
        use std::io::Read as _;
        if let Some(work) = work {
            work.check()?;
        }
        let mut bytes = Vec::new();
        let mut source = engine_jobs::open_import_file(path)?;
        let mut chunk = [0u8; 16 * 1024];
        while bytes.len() <= 10 * 1024 * 1024 {
            if let Some(work) = work {
                work.check()?;
            }
            let loaded = source.read(&mut chunk)?;
            if loaded == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..loaded]);
        }
        if bytes.len() > 10 * 1024 * 1024 {
            return Err(fail(2, "OPML file exceeds 10 MiB."));
        }
        Ok(bytes)
    }

    pub(crate) fn import_contents(
        &self,
        bytes: &[u8],
        dry_run: bool,
        format: Format,
        work: Option<&crate::jobs::Progress>,
        expected_generation: Option<u64>,
    ) -> Result<Output> {
        let mut preview = fetch::parse_opml(bytes)?;
        if let Some(work) = work {
            work.check()?;
        }
        let existing = if self.paths.db.exists() {
            self.read(|db| Ok(db.feeds()?))?
        } else {
            Vec::new()
        };
        let originally = preview.items.len();
        preview.items.retain(|item| !looks_secret(&item.url));
        preview.skipped += originally - preview.items.len();
        let known: HashSet<String> = existing
            .iter()
            .filter(|f| f.auth.is_none())
            .filter_map(|f| perch_core::subscription_url(&f.url))
            .collect();
        let existing_duplicates = preview
            .items
            .iter()
            .filter(|item| {
                perch_core::subscription_url(&item.url).is_some_and(|url| known.contains(&url))
            })
            .count();
        if dry_run {
            return render(
                format,
                json!({"valid":preview.items.len(),"skipped":preview.skipped,
                  "duplicates":preview.duplicates+existing_duplicates,
                  "feeds":preview.items.iter().map(|f|json!({"title":f.title,"url":f.url,"folders":f.folders})).collect::<Vec<_>>()
                }),
            );
        }
        let mut failures = 0usize;
        let mut imported = 0usize;
        let total = preview.items.len();
        let apply = |db: &Store| {
            if expected_generation.is_some_and(|generation| generation != self.version()) {
                return Err(fail(
                    2,
                    "The profile changed after preview. Preview the import again.",
                ));
            }
            for (index, item) in preview.items.into_iter().enumerate() {
                if let Some(work) = work {
                    work.report(index, total);
                    work.check()?;
                }
                if perch_core::subscription_url(&item.url).is_some_and(|url| known.contains(&url)) {
                    continue;
                }
                let feed = Feed {
                    title: item.title,
                    url: item.url,
                    folder: item.folders.join("/"),
                    settings: json!({"untrusted":true}),
                    ..Feed::default()
                };
                match db.add_feed(&feed) {
                    Ok(_) => imported += 1,
                    Err(storage::Error::Invalid(_)) => failures += 1,
                    // SQLite may automatically roll back on I/O or FULL. Never
                    // keep going by opening a new transaction on the next row.
                    Err(error) => return Err(error.into()),
                }
            }
            if let Some(work) = work {
                work.check()?;
            }
            Ok(())
        };
        if let Some(work) = work {
            work.report(0, total);
            self.write(|db| db.atomic(apply))?;
            work.report(total, total);
        } else if expected_generation.is_some() {
            self.write(|db| db.atomic(apply))?;
        } else {
            self.write(apply)?;
        }
        let mut out = render(
            format,
            json!({"added":imported,"duplicates":preview.duplicates+existing_duplicates,
      "skipped":preview.skipped,"failed":failures}),
        )?;
        if failures != 0 || preview.skipped != 0 {
            out.code = 7;
        }
        Ok(out)
    }

    fn export(&self, path: Option<PathBuf>) -> Result<Output> {
        let epoch = self.privacy_epoch();
        let items: Vec<_> = self
            .read(|db| Ok(db.feeds()?))?
            .into_iter()
            .filter(|f| !f.archived && f.auth.is_none() && !looks_secret(&f.url))
            .map(|f| fetch::OpmlItem {
                url: f.url,
                title: f.title,
                folders: f
                    .folder
                    .split('/')
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned)
                    .collect(),
            })
            .collect();
        let text = fetch::export_opml(&items)?;
        self.with_privacy_permission(epoch, |_| {
            if let Some(path) = path {
                use std::io::Write as _;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)?
                    .write_all(text.as_bytes())?;
                Ok(raw(format!("Exported {} subscriptions.", items.len())))
            } else {
                Ok(raw(text))
            }
        })
    }

    pub fn rule(&self, command: RuleCmd, format: Format, named: Option<&str>) -> Result<Output> {
        let rules = self.settings().rules;
        let named = named.filter(|id| !id.is_empty());
        if let Some(id) = named
            && !rules.iter().any(|rule| rule.id == id)
        {
            return Err(fail(2, "Unknown rule identifier."));
        }
        let (ids, apply) = match command {
            RuleCmd::List => return render(format, json!(rules)),
            RuleCmd::Test { articles } => (articles, false),
            RuleCmd::Apply { articles, yes } => {
                if articles.is_empty() && !yes {
                    return Err(fail(
                        2,
                        "Applying rules to the whole profile requires --yes.",
                    ));
                }
                (articles, true)
            }
        };
        let rule_set = RuleSet::compile(&rules).map_err(ConfigIssue::from_error)?;
        let evaluate = |db: &Store| -> Result<Vec<(i64, Effects)>> {
            let all = if ids.is_empty() {
                db.article_ids()?
            } else {
                ids
            };
            let effects = self.evaluate(db, &rule_set, &all, Trigger::Manual)?;
            let Some(name) = named else {
                return Ok(effects);
            };
            let mut selected = Vec::new();
            for (id, effect) in effects {
                if effect.matched.iter().any(|rule| rule == name)
                    || db.previously_matched_rule(id, name)?
                {
                    selected.push((id, effect));
                }
            }
            Ok(selected)
        };
        if apply {
            let changed = self.write(|db| {
                let changes = evaluate(db)?;
                Ok(db.apply_effects(&changes, now(), true)?)
            })?;
            render(format, json!({"changed":changed,"notified":0}))
        } else {
            let effects = self.read(evaluate)?;
            render(
                format,
                json!(effects.into_iter().map(|(id,fx)|json!({
        "article_id":id,"matched":fx.matched,"score":fx.score,"tags":fx.tags,"starred":fx.starred,
        "read_later":fx.read_later,"hidden":fx.hidden,"notification":fx.notify && !fx.suppressed,"reasons":fx.reasons
      })).collect::<Vec<_>>()),
            )
        }
    }

    fn evaluate(
        &self,
        db: &Store,
        rules: &RuleSet,
        ids: &[i64],
        trigger: Trigger,
    ) -> Result<Vec<(i64, Effects)>> {
        let clock = perch_core::Clock::new(now(), &self.settings().config.ui.datetime.timezone)
            .map_err(ConfigIssue::from_error)?;
        ids.iter()
            .map(|id| {
                let documents = db.documents(*id, true)?;
                let manual = db.manual(*id)?;
                let effects = rules
                    .evaluate_at(&documents, &manual, trigger, &clock)
                    .map_err(ConfigIssue::from_error)?;
                Ok((*id, effects))
            })
            .collect()
    }

    fn backup_list(&self, format: Format) -> Result<Output> {
        let mut paths = Vec::new();
        if self.paths.backups.exists() {
            for dir in fs::read_dir(&self.paths.backups)? {
                let item = dir?;
                if item.file_type()?.is_file() {
                    paths.push(item.path());
                } else if item.file_type()?.is_dir() && item.file_name() == "automatic" {
                    for auto in fs::read_dir(item.path())? {
                        let file = auto?;
                        if file.file_type()?.is_file() {
                            paths.push(file.path());
                        }
                    }
                }
            }
        }
        paths.sort();
        render(format, json!(paths))
    }

    fn archived_settings(staging: &std::path::Path) -> storage::Result<ConfigSet> {
        ConfigSet::load(staging)
            .map_err(|_| storage::Error::Invalid("Backup contains invalid settings"))
    }

    fn validate_archived_settings(staging: &std::path::Path) -> storage::Result<()> {
        Self::archived_settings(staging).map(|_| ())
    }

    fn backup_snapshot(
        &self,
        path: &std::path::Path,
        options: storage::ProfileBackupOptions<'_>,
        work: Option<&crate::jobs::Progress>,
    ) -> Result<()> {
        self.backup_snapshot_before_publication(path, options, work, || {})
    }

    fn backup_snapshot_before_publication(
        &self,
        path: &std::path::Path,
        options: storage::ProfileBackupOptions<'_>,
        work: Option<&crate::jobs::Progress>,
        before_publication: impl FnOnce(),
    ) -> Result<()> {
        let (active, generation, _) = self.settings_view();
        let active = serde_json::to_value(active)?;
        let privacy_epoch = self.privacy_epoch();
        let db = self.profile_reader()?;
        let cancel = work.map_or_else(
            || Arc::new(AtomicBool::new(false)),
            |work| work.cancel.clone(),
        );
        db.backup_profile_guarded(
            path,
            &self.paths.config,
            options,
            cancel,
            |complete, total| {
                if let Some(work) = work {
                    work.report(complete, total);
                }
            },
            |staging| {
                before_publication();
                let captured = serde_json::to_value(Self::archived_settings(staging)?)?;
                let live = lock(&self.live);
                if self.privacy_epoch() != privacy_epoch
                    || live.privacy_held()
                    || self.startup_privacy_hold.load(Ordering::Acquire)
                {
                    return Err(storage::Error::Cancelled);
                }
                if generation != live.generation() || captured != active {
                    return Err(storage::Error::Invalid(
                        "Backup settings do not match the active profile; apply the configuration and retry",
                    ));
                }
                // Always acquire in policy -> job order, matching
                // restrictive reload -> Registry::invalidate_private_jobs.
                let job_permit = work
                    .map(crate::jobs::Progress::publication_permit)
                    .transpose()?;
                Ok((live, job_permit))
            },
        )?;
        Ok(())
    }

    fn backup(&self, command: BackupCmd, format: Format) -> Result<Output> {
        self.backup_observed(command, format, None)
    }

    pub(crate) fn backup_observed(
        &self,
        command: BackupCmd,
        format: Format,
        work: Option<&crate::jobs::Progress>,
    ) -> Result<Output> {
        match command {
            BackupCmd::List => self.backup_list(format),
            BackupCmd::Create {
                path,
                include_history,
                include_ui_state,
            } => {
                self.allow_work(Work::Large)?;
                let automatically_managed = self.paths.backups.join("automatic");
                if let Some(target) = path.as_ref() {
                    let parent = target
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(std::path::Path::new("."));
                    if let (Ok(intended), Ok(reserved)) =
                        (parent.canonicalize(), automatically_managed.canonicalize())
                        && intended.starts_with(reserved)
                    {
                        return Err(fail(
                            2,
                            "Choose a path outside the automatic backup folder.",
                        ));
                    }
                }
                let path = path.unwrap_or_else(|| {
                    self.paths.backups.join(format!(
                        "perch-{}.db",
                        Utc::now().format("%Y%m%dT%H%M%S%.3fZ")
                    ))
                });
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                }
                let ui_path = self.paths.state.join("view-v1.json");
                let ui_state = (include_ui_state && ui_path.is_file()).then_some(ui_path.as_path());
                let options = storage::ProfileBackupOptions {
                    include_history,
                    ui_state,
                };
                self.backup_snapshot(&path, options, work)?;
                render(format, json!({"backup":path}))
            }
            BackupCmd::Restore {
                path,
                yes,
                restore_ui_state,
            } => {
                self.allow_work(Work::Large)?;
                if restore_ui_state && !self.settings().config.general.remember_ui {
                    return Err(fail(
                        3,
                        "Enable general.remember_ui before restoring view state.",
                    ));
                }
                if !yes {
                    return Err(fail(
                        2,
                        "Restore replaces this profile; specify --yes to proceed.",
                    ));
                }
                self.write(|db| {
                    db.restore_profile_with_state_checked(
                        &path,
                        &self.paths.config,
                        restore_ui_state.then_some(self.paths.state.join("view-v1.json").as_path()),
                        Self::validate_archived_settings,
                    )?;
                    // A replacement database may reuse both an article ID and
                    // its epoch. Reject selections from the previous profile.
                    self.auto_read_epoch.fetch_add(1, Ordering::Release);
                    self.config_version.fetch_add(1, Ordering::Release);
                    Ok(())
                })?;
                let _ = self.poll_config();
                render(format, json!({"restored":true}))
            }
        }
    }

    fn database(&self, command: DatabaseCmd, format: Format) -> Result<Output> {
        match command {
            DatabaseCmd::Check => {
                Store::reader(&self.paths.db)?.check()?;
                render(format, json!({"integrity":"ok"}))
            }
            DatabaseCmd::Stats => render(
                format,
                serde_json::to_value(self.read(|db| Ok(db.stats()?))?)?,
            ),
            DatabaseCmd::Resume => {
                self.resume_storage()?;
                render(format, json!({"writable":true}))
            }
            DatabaseCmd::Optimize => {
                self.allow_work(Work::Large)?;
                self.write(|db| Ok(db.optimize()?))?;
                render(format, json!({"optimized":true}))
            }
            DatabaseCmd::RebuildSearch => {
                self.allow_work(Work::Large)?;
                self.write(|db| Ok(db.rebuild_search()?))?;
                render(format, json!({"rebuilt":true}))
            }
        }
    }

    pub(crate) fn open_web(&self, url: &str, privacy_epoch: u64) -> Result<()> {
        self.with_privacy_permission(privacy_epoch, |current| {
            if let Some((program, args)) = current.config.browser.command.split_first() {
                perch_platform::open_with(program, args, url)?;
            } else {
                perch_platform::open_url(url)?;
            }
            Ok(())
        })
    }

    pub(crate) fn copy_text(&self, text: &str, privacy_epoch: u64) -> Result<()> {
        self.with_privacy_permission(privacy_epoch, |_| Ok(perch_platform::copy(text)?))
    }

    pub(crate) fn with_privacy_permission<T>(
        &self,
        privacy_epoch: u64,
        operation: impl FnOnce(&ConfigSet) -> Result<T>,
    ) -> Result<T> {
        let live = lock(&self.live);
        if self.privacy_epoch() != privacy_epoch
            || live.privacy_held()
            || self.startup_privacy_hold.load(Ordering::Acquire)
        {
            return Err(fail(
                3,
                "Profile data is withheld until the privacy settings can be applied.",
            ));
        }
        operation(live.current())
    }
    pub(crate) fn open_article_for_epoch(&self, id: i64, privacy_epoch: u64) -> Result<()> {
        let article = self.read(|db| Ok(db.article(id)?))?;
        self.open_web(&article.entry.url, privacy_epoch)?;
        if !self.read_only && !self.in_recovery() {
            self.change(&[id], Change::Open)?;
        }
        Ok(())
    }
}

fn dwell_delay(settings: &ConfigSet) -> Option<Duration> {
    let articles = &settings.config.ui.articles;
    articles
        .auto_mark_read
        .then(|| articles.auto_mark_read_delay())
}

fn build_admission(settings: &ConfigSet) -> Arc<Admission> {
    let refresh = &settings.config.refresh;
    let spacing = std::time::Duration::from_millis(
        config::duration_ms(&refresh.host_interval)
            .ok()
            .and_then(|x| u64::try_from(x).ok())
            .unwrap_or(1000),
    );
    Arc::new(Admission::new(
        refresh.concurrency,
        refresh.per_host,
        spacing,
    ))
}
fn display_feed(mut feed: Feed, settings: &ConfigSet) -> Result<Value> {
    let at = now();
    feed_schedule::reconcile(&mut feed, settings, at);
    let mut row = without(serde_json::to_value(&feed)?, &["etag", "last_modified"]);
    row["effective_settings"] = feed_validation::effective(&feed, settings);
    row["next_fetch_reason"] = feed.settings[feed_schedule::REASON].clone();
    row["stale"] = json!(feed_validation::stale(&feed, settings, at));
    row["pending_move"] = feed.settings["pending_move"]
        .as_str()
        .filter(|url| feed.auth.is_none() && !looks_secret(url))
        .map_or(Value::Null, |url| json!(url));
    if let Some(raw) = row.get_mut("settings").and_then(Value::as_object_mut) {
        for key in [
            "refresh_memory",
            "transport_generation",
            "retry_not_before",
            "schedule_reason",
            "startup_not_before",
            "pending_move",
            "last_new_article_at",
            feed_schedule::LEGACY,
            feed_schedule::POLICY,
        ] {
            raw.remove(key);
        }
    }
    if feed.auth.is_some() || looks_secret(&feed.url) {
        row["url"] = json!("[protected]");
    }
    if feed.next_fetch == refresh::NEVER || feed.next_fetch <= 0 {
        row["next_fetch"] = Value::Null;
    }
    Ok(convert_dates(row, &["next_fetch", "last_fetch"]))
}

fn display_article(article: Article, full: bool) -> Result<Value> {
    if full {
        let mut out = convert_dates(
            serde_json::to_value(&article)?,
            &["fetched", "updated", "read_at"],
        );
        out["entry"] = convert_dates(serde_json::to_value(&article.entry)?, &["published"]);
        return Ok(out);
    }
    Ok(
        json!({"id":article.id,"title":article.entry.title,"feed_id":article.entry.feed_id,
    "time":time(article.fetched),"published":article.entry.published.map(time),
    "updated":time(article.updated),"unread":article.read_at.is_none(),"score":article.score,
    "starred":article.starred,"hidden":article.hidden,"read_later":article.read_later,
    "tags":article.tags,"unconfirmed":article.unconfirmed,"sources":article.sources}),
    )
}

fn looks_secret(input: &str) -> bool {
    fetch::sensitive_url(input)
}

#[cfg(test)]
mod dwell_tests {
    use super::*;
    use crate::cli::Ids;

    fn fixture() -> Result<(tempfile::TempDir, Engine, Article)> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::resolve(&config::Options {
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            ..Default::default()
        })?;
        fs::create_dir_all(&paths.config)?;
        let engine = Engine::new(paths, false)?;
        engine.ensure_database()?;
        let row = engine.write(|db| {
            let feed = db.add_feed(&Feed {
                url: "https://dwell.invalid/feed".into(),
                folder: "Parent/Child".into(),
                ..Default::default()
            })?;
            let story = Entry {
                external_id: Some("1".into()),
                title: "Synthetic dwell".into(),
                url: "https://dwell.invalid/1".into(),
                ..Default::default()
            };
            let id = db.ingest(feed, &[story], now())?.new[0];
            Ok(db.article(id)?)
        })?;
        Ok((tmp, engine, row))
    }

    fn fire(engine: &Engine, article: &Article, epoch: u64, ms: u64) -> Result<bool> {
        Ok(engine
            .auto_mark_read(article.id, article.read_epoch, epoch, ms, Arc::default())?
            .is_some())
    }

    #[test]
    fn cli_mutations_guard_the_logical_row_not_the_entire_profile() -> Result<()> {
        let (_tmp, engine, row) = fixture()?;
        let (policy, delay) = engine.auto_mark_read_policy();
        assert_eq!(delay, Some(Duration::from_secs(3)));
        let ids = || Ids { ids: vec![row.id] };
        for edit in [ArticleCmd::Read(ids()), ArticleCmd::Unread(ids())] {
            engine.execute_ipc(Command::Article(edit), Format::Json, false)?;
        }
        let version = engine.version();
        assert!(!fire(&engine, &row, policy, 3000)?);
        assert_eq!(engine.version(), version);
        let current = engine.read(|db| Ok(db.article(row.id)?))?;
        assert_ne!(current.read_epoch, row.read_epoch);
        engine.change(&[row.id], Change::Star(true))?;
        let version = engine.version();
        let (before, after, delta) = engine
            .auto_mark_read(row.id, current.read_epoch, policy, 3000, Arc::default())?
            .expect("fresh deliberate selection");
        assert_eq!((before, after), (version, version + 1));
        assert_eq!((delta.total, delta.starred), (1, 1));
        assert_eq!(delta.folders["Parent"], 1);
        assert_eq!(delta.folders["Parent/Child"], 1);
        assert_eq!(delta.feeds[&row.entry.feed_id], 1);
        assert!(!fire(&engine, &current, policy, 3000)?);
        assert_eq!(engine.version(), after);
        assert_eq!(engine.read(|db| Ok(db.unread()?))?, 0);
        Ok(())
    }

    #[test]
    fn stale_request_is_denied_after_cancellation_while_writer_is_reserved() -> Result<()> {
        let (_tmp, engine, row) = fixture()?;
        let (policy, _) = engine.auto_mark_read_policy();
        let version = engine.version();
        let cancel = Arc::new(AtomicBool::new(false));
        let start = std::sync::Barrier::new(2);
        let result = std::thread::scope(|threads| {
            let guard = lock(&engine.write_gate);
            let pending = threads.spawn(|| {
                start.wait();
                engine.auto_mark_read(row.id, row.read_epoch, policy, 3000, cancel.clone())
            });
            start.wait();
            cancel.store(true, Ordering::Release);
            drop(guard);
            pending.join().unwrap()
        })?;
        assert!(result.is_none());
        assert_eq!(engine.version(), version);
        assert_eq!(engine.read(|db| Ok(db.article(row.id)?))?, row);
        Ok(())
    }

    #[test]
    fn deny_read_only_focus_shutdown_recovery_and_space_pressure() -> Result<()> {
        let (_tmp, engine, row) = fixture()?;
        let (policy, _) = engine.auto_mark_read_policy();
        let version = engine.version();
        let blocked = |app: &Engine| -> Result<()> {
            assert_eq!(app.auto_mark_read_policy().1, None);
            assert!(!fire(app, &row, app.auto_mark_read_policy().0, 3000)?);
            Ok(())
        };
        blocked(&Engine::new(engine.paths.clone(), true)?)?;
        engine.focused.store(false, Ordering::Release);
        assert!(!fire(&engine, &row, policy, 3000)?);
        engine.focused.store(true, Ordering::Release);
        engine.startup_privacy_hold.store(true, Ordering::Release);
        blocked(&engine)?;
        engine.startup_privacy_hold.store(false, Ordering::Release);
        let stopping = Engine::new(engine.paths.clone(), false)?;
        stopping.stop();
        blocked(&stopping)?;
        let recovery = Engine::new(engine.paths.clone(), false)?;
        recovery.enter_database_recovery(&anyhow::anyhow!("isolated fixture"));
        blocked(&recovery)?;
        fs::write(engine.paths.config.join("config.toml"), "invalid TOML")?;
        let invalid = Engine::new(engine.paths.clone(), false)?;
        assert!(invalid.in_recovery());
        blocked(&invalid)?;
        engine.resources.failed_write(&engine.paths.cache);
        blocked(&engine)?;
        assert_eq!(engine.version(), version);
        assert_eq!(Store::reader(&engine.paths.db)?.article(row.id)?, row);
        Ok(())
    }

    #[test]
    fn hot_reload_only_retires_effective_dwell_policy_changes() -> Result<()> {
        let (_tmp, engine, row) = fixture()?;
        let refresh = |text: &str, valid: bool| -> Result<()> {
            fs::write(engine.paths.config.join("config.toml"), text)?;
            let timeout = Instant::now() + Duration::from_secs(7);
            loop {
                match engine.poll_config() {
                    Ok(false) => {}
                    Ok(true) if valid => return Ok(()),
                    Err(_) if !valid => return Ok(()),
                    other => bail!("Unexpected reload result: {other:?}"),
                }
                if Instant::now() >= timeout {
                    bail!("Dwell policy reload timed out");
                }
                std::thread::sleep(Duration::from_millis(110));
            }
        };
        let original = engine.auto_mark_read_policy();
        assert!(!fire(&engine, &row, original.0, 1000)?);
        refresh(
            "[ui]\nguide=false\n[ui.articles]\nauto_mark_read_delay='3000ms'\n",
            true,
        )?;
        assert_eq!(engine.auto_mark_read_policy(), original);
        refresh("[ui.articles]\nauto_mark_read_delay='0ms'\n", false)?;
        assert_eq!(engine.auto_mark_read_policy(), original);
        refresh("[ui.articles]\nauto_mark_read=false\n", true)?;
        let disabled = engine.auto_mark_read_policy();
        assert!(disabled.0 > original.0 && disabled.1.is_none());
        assert!(!fire(&engine, &row, original.0, 3000)?);
        refresh("[ui.articles]\nauto_mark_read=true\n", true)?;
        let resumed = engine.auto_mark_read_policy();
        assert!(resumed.0 > disabled.0);
        assert_eq!(resumed.1, original.1);
        assert!(!fire(&engine, &row, original.0, 3000)?);
        refresh("[ui.articles]\nauto_mark_read_delay='500ms'\n", true)?;
        let short = engine.auto_mark_read_policy();
        assert!(short.0 > resumed.0);
        assert_eq!(short.1, Some(Duration::from_millis(500)));
        assert!(!fire(&engine, &row, resumed.0, 3000)?);
        assert!(fire(&engine, &row, short.0, 500)?);
        Ok(())
    }

    #[test]
    fn restore_invalidates_old_profile_even_with_identical_article_ids_and_epochs() -> Result<()> {
        let (tmp, engine, row) = fixture()?;
        let path = tmp.path().join("copy.db");
        let (policy, _) = engine.auto_mark_read_policy();
        engine.backup(
            BackupCmd::Create {
                path: Some(path.clone()),
                include_history: false,
                include_ui_state: false,
            },
            Format::Json,
        )?;
        engine.backup(
            BackupCmd::Restore {
                path,
                yes: true,
                restore_ui_state: false,
            },
            Format::Json,
        )?;
        assert_eq!(engine.read(|db| Ok(db.article(row.id)?))?, row);
        assert!(!fire(&engine, &row, policy, 3000)?);
        let next = engine.auto_mark_read_policy().0;
        assert!(next > policy);
        assert!(fire(&engine, &row, next, 3000)?);
        Ok(())
    }
}
