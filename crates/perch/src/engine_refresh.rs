use std::time::{Duration, Instant};

use super::*;

#[derive(Debug, serde::Serialize)]
pub struct RefreshReport {
    pub feed_id: i64,
    pub status: String,
    pub added: usize,
    pub updated: usize,
    pub next_fetch: i64,
    pub notice: String,
    pub code: u8,
}

impl RefreshReport {
    pub fn into_json(self) -> Value {
        convert_dates(
            serde_json::to_value(self).unwrap_or_default(),
            &["next_fetch"],
        )
    }
}

fn public_status(status: u16) -> (Outcome, u8, &'static str) {
    match status {
        200..=299 | 304 => (Outcome::Success, 0, "OK"),
        401 => (Outcome::Auth, 6, "Credentials required"),
        403 | 404 => (Outcome::Inaccessible, 5, "Resource unavailable"),
        410 => (Outcome::Gone, 5, "Subscription retired"),
        429 => (Outcome::Transient, 5, "Rate limited"),
        _ => (Outcome::Transient, 5, "HTTP request failed"),
    }
}

fn configured_duration(value: &str, fallback_ms: u64) -> Duration {
    Duration::from_millis(
        config::duration_ms(value)
            .ok()
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(fallback_ms),
    )
}

fn schedule_reason(feed: &Feed) -> &str {
    feed.settings
        .get(feed_schedule::REASON)
        .and_then(Value::as_str)
        .unwrap_or("not calculated")
}

impl Engine {
    pub(super) fn persistable_feed(&self, feed: &mut Feed) {
        if !feed.settings.is_object() {
            feed.settings = json!({});
        }
        let settings = self.settings();
        let profile_allows = feed.auth.as_ref().is_none_or(|id| {
            settings
                .config
                .auth
                .get(id)
                .is_some_and(|auth| auth.store_content)
        });
        let does_not_opt_out = feed
            .settings
            .get("persist_content_override")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        feed.settings["persist_content"] = json!(profile_allows && does_not_opt_out);
    }

    pub(super) fn fetch_once(
        &self,
        feed: &Feed,
        force: bool,
        untrusted: bool,
    ) -> Result<(fetch::Fetch, blake3::Hash)> {
        self.allow_work(Work::Fetch)?;
        let _guard = lock(&self.refresh_gate);
        self.cancel_fetch.store(false, Ordering::Release);
        let context = self.job_context();
        let policy = feed_schedule::transport_policy(&context.config, feed);
        let response = self
            .runtime
            .block_on(fetch_with_context(&context, feed, force, untrusted, false))?;
        Ok((response, policy))
    }

    pub fn fetch_image(&self, url: &str) -> Result<Vec<u8>> {
        self.allow_work(Work::Fetch)?;
        let feed = Feed {
            url: url.to_owned(),
            ..Feed::default()
        };
        if self.settings().config.general.offline {
            return Err(fail(5, "Offline mode is enabled."));
        }
        let context = self.job_context();
        let (_, options, _) = transport_options(
            &context.config,
            &feed,
            false,
            true,
            perch_platform::read_secret,
        )?;
        self.runtime.block_on(async {
            let _permit = context
                .admit
                .acquire(url)
                .await
                .map_err(|_| fail(2, "Invalid image URL."))?;
            dispatch_ready(&context, &feed, false)?;
            Ok(fetch::fetch_image(url, &options).await?)
        })
    }

    pub(crate) fn refresh(&self, scope: Scope, force: bool) -> Result<Vec<RefreshReport>> {
        self.refresh_observed(scope, force, None)
    }

    pub(crate) fn refresh_observed(
        &self,
        scope: Scope,
        force: bool,
        observer: Option<&crate::jobs::Progress>,
    ) -> Result<Vec<RefreshReport>> {
        let cancelled = || {
            self.cancel_fetch.load(Ordering::Acquire)
                || self.stopping()
                || observer.is_some_and(|view| view.cancel.load(Ordering::Acquire))
        };
        if self.stopping() {
            return Err(fail(8, "The reader is shutting down."));
        }
        self.allow_work(Work::Fetch)?;
        if self.read_only {
            return Err(fail(2, "Cannot update a read-only profile."));
        }
        if self.in_recovery() {
            return Err(fail(3, "Cannot update while configuration is invalid."));
        }
        if self.settings().config.general.offline {
            return Err(fail(5, "Offline mode is enabled."));
        }
        let _guard = self
            .refresh_gate
            .try_lock()
            .map_err(|_| fail(8, "An update is already in progress."))?;
        self.cancel_fetch.store(false, Ordering::Release);
        let at = now();
        let snapshot_epoch = lock(&self.feed_dispatch).epoch;
        let subscriptions = self.read(|db| Ok(db.feeds()?))?;
        if let Scope::One(wanted) = scope
            && !subscriptions.iter().any(|f| f.id == wanted)
        {
            return Err(fail(2, "Unknown subscription."));
        }
        let settings = self.settings();
        let subscriptions: Vec<_> = {
            let monotonic_now = Instant::now();
            let mut retries = lock(&self.retry_monotonic);
            retries.retain(|_, deadline| *deadline > monotonic_now);
            subscriptions
                .into_iter()
                .filter(|f| {
                    let scheduled = feed_schedule::decision(f, &settings, at).at;
                    feed_schedule::retry_deadline(f) <= at
                        && !retries.contains_key(&f.id)
                        && (!matches!(scope, Scope::Failed) || f.failures > 0)
                        && scope.selects(f.id, f.archived, f.paused, scheduled, at)
                })
                .collect()
        };
        self.runtime.block_on(async {
            let concurrency = self.settings().config.refresh.concurrency.clamp(1, 16);
            let total = subscriptions.len();
            if let Some(view)=observer{view.total.store(total,Ordering::Release);}
            let mut remaining = subscriptions.into_iter();
            let mut jobs = JoinSet::new();
            let mut reports = Vec::with_capacity(total);
            // Drive bounded borrowed futures in waves, keeping the HTTP work independent
            // of the blocking SQLite writer on this caller's dedicated thread.
            for _ in 0..concurrency {
                if let Some(feed) = remaining.next() {
                    let mut engine=self.job_context();
                    engine.feed_epoch=snapshot_epoch;
                    jobs.spawn(async move { run_job(engine, feed, force,matches!(scope,Scope::Due)).await });
                }
            }
            while !jobs.is_empty() {
                let next=tokio::select! { result=jobs.join_next()=>result, ()=tokio::time::sleep(Duration::from_millis(100))=>None };
                if cancelled() {
                    jobs.abort_all();
                    if reports.is_empty() {
                        return Err(fail(7, "Refresh cancelled."));
                    }
                    reports.push(RefreshReport {
                        feed_id: 0,
                        status: "cancelled".into(),
                        added: 0,
                        updated: 0,
                        next_fetch: refresh::NEVER,
                        notice: "Some feeds were not updated.".into(),
                        code: 7,
                    });
                    break;
                }
                let Some(next)=next else { continue };
                let (mut feed, result, observed, elapsed, policy) = next?;
                let report = match result {
                    Ok(response) => self.accept_timed(&mut feed, response, observed, elapsed, false,policy),
                    Err(error) if error_code(&error)==7 => Ok(RefreshReport {
                        feed_id:feed.id,status:"deferred".into(),added:0,updated:0,
                        next_fetch:feed_schedule::decision(&feed,&self.settings(),now()).at,
                        notice:error.to_string(),code:0,
                    }),
                    Err(error) => self.record_error(&mut feed, observed, elapsed, &error,policy),
                };
                reports.push(report.unwrap_or_else(|e| RefreshReport {
                    feed_id: feed.id,
                    status: "failed".into(),
                    added: 0,
                    updated: 0,
                    next_fetch: feed.next_fetch,
                    notice: format!("Could not save feed update (category {}).", error_code(&e)),
                    code: error_code(&e),
                }));
                if let Some(view)=observer{view.complete.fetch_add(1,Ordering::Release);}
                if let Some(feed) = remaining.next() {
                    let mut engine=self.job_context();
                    engine.feed_epoch=snapshot_epoch;
                    jobs.spawn(async move { run_job(engine, feed, force,matches!(scope,Scope::Due)).await });
                }
            }
            reports.sort_by_key(|report| report.feed_id);
            Ok(reports)
        })
    }

    fn job_context(&self) -> JobContext {
        let feed_epoch = lock(&self.feed_dispatch).epoch;
        let live = lock(&self.live);
        JobContext {
            config: live.current().clone(),
            live: self.live.clone(),
            feed_dispatch: self.feed_dispatch.clone(),
            feed_epoch,
            db_path: self.paths.db.clone(),
            admit: self.admission(),
            oauth_locks: self.oauth_locks.clone(),
        }
    }

    fn record_error(
        &self,
        feed: &mut Feed,
        at: i64,
        elapsed_ms: i64,
        error: &anyhow::Error,
        policy: blake3::Hash,
    ) -> Result<RefreshReport> {
        let code = error_code(error);
        let cause = if code == 6 {
            Outcome::Auth
        } else {
            Outcome::Transient
        };
        let problem = match error.downcast_ref::<fetch::Error>() {
            Some(fetch::Error::Tls) => "TLS certificate or handshake failed",
            Some(fetch::Error::UnsupportedEncoding) => "Unsupported or invalid feed encoding",
            Some(fetch::Error::Malformed) => "Feed document could not be parsed",
            Some(fetch::Error::Timeout) => "Network request timed out",
            _ if code == 6 => "Authentication required",
            _ => "Request, decoding, or import failed",
        };
        let reason = self.write(|db| {
            db.atomic(|db| {
                let live = db.feed(feed.id)?;
                let settings = self.settings();
                if feed_schedule::transport_changed(feed, &live)
                    || feed_schedule::transport_policy(&settings, &live) != policy
                    || settings.config.general.offline
                {
                    return Err(fail(
                        7,
                        "Skipped an error from a subscription changed during the download.",
                    ));
                }
                *feed = live;
                feed.failures = feed.failures.saturating_add(1);
                feed_schedule::record(feed, at, cause, None, None, None);
                feed_schedule::reconcile(feed, &settings, at);
                let reason = format!("{problem}; next: {}", schedule_reason(feed));
                db.save_feed(feed)?;
                db.record_fetch(
                    feed,
                    &FetchRecord {
                        at,
                        status: "failed".into(),
                        elapsed_ms,
                        bytes: 0,
                        added: 0,
                        updated: 0,
                        reason: reason.clone(),
                    },
                )?;
                Ok(reason)
            })
        })?;
        Ok(RefreshReport {
            feed_id: feed.id,
            status: "failed".into(),
            added: 0,
            updated: 0,
            next_fetch: feed.next_fetch,
            notice: reason,
            code,
        })
    }

    #[cfg(test)]
    pub(super) fn accept(
        &self,
        feed: &mut Feed,
        response: fetch::Fetch,
        at: i64,
        force_suppress: bool,
    ) -> Result<RefreshReport> {
        self.accept_timed(
            feed,
            response,
            at,
            0,
            force_suppress,
            feed_schedule::transport_policy(&self.settings(), feed),
        )
    }

    pub(super) fn accept_timed(
        &self,
        feed: &mut Feed,
        response: fetch::Fetch,
        at: i64,
        elapsed_ms: i64,
        force_suppress: bool,
        policy: blake3::Hash,
    ) -> Result<RefreshReport> {
        let (mut outcome, mut code, mut message) = public_status(response.status);
        if code == 0 && response.status != 304 && response.feed.is_none() {
            outcome = Outcome::Transient;
            code = 5;
            message = "Response did not contain a readable feed";
        }
        let cache_prohibited = response.no_store;
        let body_ttl = response.feed.as_ref().map(|parsed| parsed.ttl);
        let retry_after = response.retry_after;
        let mut added = 0;
        let mut updated = 0;
        let mut parse_warnings = 0;

        let mut notices = Vec::new();
        let mut proposal = String::new();
        let notice = self.write(|db| {
            let mut commit_guard = None;
            let result = db.atomic(|db| {
                let settings = self.settings();
                let current = db.feed(feed.id)?;
                if feed_schedule::transport_changed(feed, &current)
                    || feed_schedule::transport_policy(&settings, &current) != policy
                    || settings.config.general.offline
                {
                    return Err(fail(
                        7,
                        "Skipped a fetch for a subscription changed during the download.",
                    ));
                }
                *feed = current;
                let initial = feed.last_fetch.is_none();
                let title_uses_url = feed.title.is_empty() || feed.title == feed.url;
                if code == 0
                    && response.feed.as_ref().is_some_and(|f| f.skipped == 0)
                    && let Some(map) = feed.settings.as_object_mut()
                {
                    map.remove("pending_move");
                }
                if code == 0
                    && response.feed.as_ref().is_some_and(|f| f.skipped == 0)
                    && let Some(redirect) = response
                        .redirects
                        .iter()
                        .take_while(|r| !r.sensitive && matches!(r.status, 301 | 308))
                        .last()
                    && feed.auth.is_none()
                    && !looks_secret(&redirect.url)
                    && redirect.url != feed.url
                {
                    if feed_schedule::same_origin(&feed.url, &redirect.url)
                        && feed.settings.get("auto_move").and_then(Value::as_bool) == Some(true)
                        && !db.feeds()?.iter().any(|other| {
                            other.id != feed.id && other.url == redirect.url && other.auth.is_none()
                        })
                    {
                        feed.url = redirect.url.clone();
                        proposal = format!("; moved permanently to {}", public_name(&redirect.url));
                    } else {
                        feed.settings["pending_move"] = json!(redirect.url);
                        proposal = format!(
                            "; permanent URL change proposed: {}",
                            public_name(&redirect.url)
                        );
                    }
                }
                if code == 0 {
                    let previous = feed
                        .settings
                        .get("persist_content")
                        .and_then(Value::as_bool);
                    self.persistable_feed(feed);
                    if previous
                        != feed
                            .settings
                            .get("persist_content")
                            .and_then(Value::as_bool)
                    {
                        db.save_feed(feed)?;
                    }
                    if let Some(contents) = response.feed {
                        parse_warnings = contents.diagnostics.len();
                        feed.settings["rss_skip_hours"] = json!(contents.skip_hours);
                        feed.settings["rss_skip_days"] = json!(contents.skip_days);
                        if title_uses_url {
                            feed.title = contents.title;
                        }
                        self.persistable_feed(feed);
                        let entries: Vec<_> = contents
                            .entries
                            .into_iter()
                            .map(|entry| Entry {
                                external_id: entry.external_id,
                                title: entry.title,
                                url: entry
                                    .url
                                    .filter(|url| !looks_secret(url))
                                    .unwrap_or_default(),
                                author: entry.author,
                                summary: entry.summary,
                                body: entry.body,
                                published: entry.published,
                                attachments: entry
                                    .attachments
                                    .into_iter()
                                    .filter(|attachment| !looks_secret(&attachment.url))
                                    .map(|attachment| Attachment {
                                        url: attachment.url,
                                        mime: attachment.mime.unwrap_or_default(),
                                        size: attachment.size.and_then(|x| i64::try_from(x).ok()),
                                    })
                                    .collect(),
                                ..Entry::default()
                            })
                            .collect();
                        db.save_feed(feed)?;
                        let result = db.ingest_with_update_policy(
                            feed.id,
                            &entries,
                            at,
                            settings.config.storage.unread_on_update,
                        )?;
                        added = result.new.len();
                        updated = result.updated.len();
                        if !settings.rules.is_empty() {
                            let rules = RuleSet::compile(&settings.rules)
                                .map_err(ConfigIssue::from_error)?;
                            let mut all = Vec::new();
                            for (ids, trigger) in [
                                (&result.new, Trigger::NewArticle),
                                (&result.updated, Trigger::ArticleUpdated),
                                (&result.new_sources, Trigger::NewSource),
                            ] {
                                let duplicate = matches!(trigger, Trigger::NewSource);
                                let effects = self.evaluate(db, &rules, ids, trigger)?;
                                if !initial && !force_suppress {
                                    notices.extend(
                                        effects
                                            .iter()
                                            .filter(|(_, effect)| {
                                                effect.notify
                                                    && !effect.suppressed
                                                    && !effect.hidden
                                            })
                                            .filter(|(_, e)| {
                                                !e.read || settings.config.notifications.allow_read
                                            })
                                            .filter(|_| {
                                                !duplicate
                                                    || settings
                                                        .config
                                                        .notifications
                                                        .allow_duplicates
                                            })
                                            .map(|(id, _)| *id),
                                    );
                                }
                                all.extend(effects);
                            }
                            db.apply_effects(&all, at, false)?;
                        }
                        feed.etag = response.etag;
                        feed.last_modified = response.last_modified;
                    } else {
                        if response.etag.is_some() {
                            feed.etag = response.etag;
                        }
                        if response.last_modified.is_some() {
                            feed.last_modified = response.last_modified;
                        }
                    }
                    if cache_prohibited || feed_schedule::uses_private_url(&settings, feed) {
                        feed.etag = None;
                        feed.last_modified = None;
                    }
                    feed.settings[feed_schedule::POLICY] = json!(
                        feed_schedule::transport_policy(&settings, feed)
                            .to_hex()
                            .as_str()
                    );
                    if added > 0 || feed.settings.get("last_new_article_at").is_none() {
                        feed.settings["last_new_article_at"] = json!(if added > 0 {
                            at
                        } else {
                            feed.last_fetch.unwrap_or(at)
                        });
                    }
                    feed.failures = 0;
                    feed.last_fetch = Some(at);
                } else {
                    feed.failures = feed.failures.saturating_add(1);
                    if matches!(outcome, Outcome::Gone) {
                        feed.paused = true;
                    }
                }
                feed_schedule::record(
                    feed,
                    at,
                    outcome,
                    response.cache_fresh_for,
                    body_ttl,
                    retry_after,
                );
                feed_schedule::reconcile(feed, &settings, at);
                let mut reason = format!("{message}{proposal}");
                if let Some(delay) = response.retry_after {
                    reason.push_str(&format!("; Retry-After {delay}s"));
                }
                if code == 0
                    && let Some(delay) = response.cache_fresh_for.filter(|n| *n > 0)
                {
                    reason.push_str(&format!("; HTTP freshness {delay}s"));
                }
                reason.push_str("; next: ");
                reason.push_str(schedule_reason(feed));
                if parse_warnings > 0 {
                    reason.push_str(&format!("; {parse_warnings} item diagnostics"));
                }
                let surge = feed_validation::surge_limit(feed, &settings);
                if surge > 0 && added as u64 > u64::from(surge) {
                    reason.push_str("; unusually many new articles");
                }
                let record = FetchRecord {
                    at,
                    status: response.status.to_string(),
                    elapsed_ms,
                    bytes: i64::try_from(response.bytes).unwrap_or(i64::MAX),
                    added: added as i64,
                    updated: updated as i64,
                    reason: reason.clone(),
                };
                db.save_feed(feed)?;
                db.record_fetch(feed, &record)?;
                // A restrictive candidate can be observed while this
                // transaction is computing. Hold its publication lock from
                // this last check through the actual SQLite commit.
                let live = lock(&self.live);
                if live.network_held() || live.privacy_held() {
                    return Err(fail(7, "Discarded a download restricted by new settings."));
                }
                commit_guard = Some(live);
                Ok(reason)
            });
            drop(commit_guard);
            result
        })?;
        if let Some(seconds) = retry_after
            && let Some(deadline) = Instant::now().checked_add(Duration::from_secs(seconds))
        {
            let mut retries = lock(&self.retry_monotonic);
            retries
                .entry(feed.id)
                .and_modify(|known| *known = (*known).max(deadline))
                .or_insert(deadline);
        }
        if !notices.is_empty() {
            let settings = self.settings();
            let policy = &settings.config.notifications;
            if let Some(reason) = notifications::suppressed(
                policy,
                self.focused.load(Ordering::Acquire),
                at,
                &settings.config.ui.datetime.timezone,
            ) {
                notices.sort_unstable();
                notices.dedup();
                self.write(|db| {
                    db.atomic(|db| {
                        for id in notices {
                            db.record_notification(&Notification {
                                at,
                                article_id: id,
                                reason: reason.reason().into(),
                                result: "suppressed".into(),
                            })?;
                        }
                        Ok(())
                    })
                })?;
            } else {
                let mut pending = lock(&self.notices);
                for id in notices {
                    if pending.len() >= 10_000 {
                        break;
                    }
                    pending.entry(id).or_insert(at);
                }
            }
        }
        Ok(RefreshReport {
            feed_id: feed.id,
            status: response.status.to_string(),
            added,
            updated,
            next_fetch: feed.next_fetch,
            notice,
            code,
        })
    }

    pub(crate) fn feed_diagnostics(&self) -> Result<Vec<String>> {
        let settings = self.settings();
        let at = now();
        self.read(|db| {
            Ok(db
                .feeds()?
                .iter()
                .filter(|f| !f.archived)
                .map(|feed| {
                    let plan = feed_schedule::decision(feed, &settings, at);
                    let next = match plan.at {
                        refresh::NEVER => "none".to_owned(),
                        n if n <= at => "due".to_owned(),
                        n => time(n).as_str().unwrap_or("unknown").to_owned(),
                    };
                    let stale = if feed_validation::stale(feed, &settings, at) {
                        " · feed may be stale"
                    } else {
                        ""
                    };
                    let failures = if feed.failures > 0 {
                        format!(" · {} unsuccessful updates", feed.failures)
                    } else {
                        String::new()
                    };
                    format!(
                        "{} · next: {next} ({}){stale}{failures}",
                        public_name(&feed.title),
                        plan.reason
                    )
                })
                .collect())
        })
    }

    pub fn scheduled_tick(&self) -> Result<()> {
        self.probe_disk();
        let _ = self.poll_config();
        if self.in_recovery()
            || self.read_only
            || self.stopping()
            || self.storage_recovery().is_some()
        {
            return Ok(());
        }
        let settings = self.settings();
        if !lock(&self.started).replace(true).unwrap_or(false) && !settings.config.refresh.startup {
            self.postpone_start()?;
        } else if !settings.config.general.offline
            && self.resources.health().phase.allows(Work::Fetch)
            && let Err(e) = self.refresh(Scope::Due, false)
            && error_code(&e) != 8
        {
            return Err(e);
        }
        self.flush_notices()?;
        let when = now();
        {
            let mut checked = lock(&self.cache_checked);
            if when.saturating_sub(*checked) >= 60_000 {
                let size = config::size_bytes(&settings.config.cache.max_size).unwrap_or_default();
                let idle =
                    when.saturating_sub(self.last_user_activity.load(Ordering::Relaxed)) >= 900_000;
                self.resources.trim_cache(
                    &self.paths.cache,
                    size,
                    idle.then_some(Duration::from_secs(900)),
                )?;
                *checked = when;
            }
        }
        let last = lock(&self.last_maintenance);
        let day = i64::from(profile_date(&settings.config.ui.datetime.timezone).num_days_from_ce());
        if *last == Some(day) {
            return Ok(());
        }
        drop(last);
        self.maintain(&settings)?;
        *lock(&self.last_maintenance) = Some(day);
        Ok(())
    }

    fn postpone_start(&self) -> Result<()> {
        let settings = self.settings();
        self.write(|db| {
            let at = now();
            for mut feed in db.feeds()? {
                if feed_schedule::decision(&feed, &settings, at).at <= at
                    && let Some(delay) = feed_validation::interval(&feed, &settings)
                {
                    feed.settings[feed_schedule::STARTUP] = json!(at.saturating_add(delay));
                    feed_schedule::reconcile(&mut feed, &settings, at);
                    db.save_feed(&feed)?;
                }
            }
            Ok(())
        })
    }

    fn maintain(&self, settings: &ConfigSet) -> Result<()> {
        let retention = config::duration_ms(&settings.config.storage.retention)
            .ok()
            .map(|ms| (ms / 86_400_000).max(1));
        let cap = settings
            .config
            .storage
            .max_entries
            .and_then(|n| i64::try_from(n).ok());
        // A finite per-feed override still applies when both global limits are disabled.
        if self.resources.health().phase.allows(Work::Large) {
            self.write(|db| Ok(db.prune(now(), retention, cap)?))?;
        }
        if settings.config.backup.daily && self.resources.health().phase.allows(Work::Large) {
            self.daily_backups(settings)?;
        }
        Ok(())
    }

    fn daily_backups(&self, settings: &ConfigSet) -> Result<()> {
        let dir = self.paths.backups.join("automatic");
        fs::create_dir_all(&self.paths.backups)?;
        const MARKER: &str = "Perch automatic backup namespace v1\n";
        match fs::create_dir(&dir) {
            Ok(()) => fs::write(dir.join(".managed"), MARKER)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let canonical = dir.canonicalize()?;
        if canonical.parent() != Some(self.paths.backups.canonicalize()?.as_path())
            || canonical.file_name() != Some(std::ffi::OsStr::new("automatic"))
        {
            return Err(fail(
                4,
                "Automatic backup folder is redirected outside the profile.",
            ));
        }
        let marker = dir.join(".managed");
        if !fs::symlink_metadata(&marker).is_ok_and(|metadata| {
            metadata.file_type().is_file() && metadata.len() == MARKER.len() as u64
        }) || fs::read_to_string(&marker)? != MARKER
        {
            return Err(fail(
                4,
                "No ownership marker for the automatic backup folder.",
            ));
        }
        let today = profile_date(&settings.config.ui.datetime.timezone);
        let current = dir.join(format!("auto-{today}.db"));
        if !current.try_exists()? {
            let state = self.paths.state.join("view-v1.json");
            let ui = (settings.config.backup.include_ui_state
                && settings.config.general.remember_ui
                && state.is_file())
            .then_some(state.as_path());
            let opts = storage::ProfileBackupOptions {
                include_history: settings.config.backup.include_history,
                ui_state: ui,
            };
            self.backup_snapshot(&current, opts, None)?;
        }
        if !fs::symlink_metadata(&current)?.file_type().is_file() {
            return Err(fail(4, "Automatic backup path is not an ordinary file."));
        }
        Store::reader(&current)?.check_profile_backup(Self::validate_archived_settings)?;
        let mut snapshots = Vec::new();
        for item in fs::read_dir(&dir)? {
            let entry = item?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            if let Some(date) = automatic_date(&entry.file_name().to_string_lossy())
                && date <= today
            {
                snapshots.push((date, entry));
            }
        }
        snapshots.sort_by_key(|(date, _)| std::cmp::Reverse(*date));
        let size_cap = byte_size(&settings.config.backup.max_size).unwrap_or(u64::MAX);
        let mut bytes = 0u64;
        for (index, (_, entry)) in snapshots.into_iter().enumerate() {
            let size = entry.metadata()?.len();
            if index != 0
                && (index >= settings.config.backup.generations
                    || bytes.saturating_add(size) > size_cap)
            {
                fs::remove_file(entry.path())?;
            } else {
                bytes = bytes.saturating_add(size);
            }
        }
        Ok(())
    }

    pub(crate) fn flush_notices(&self) -> Result<()> {
        let epoch = self.privacy_epoch();
        let settings = self.settings();
        let policy = &settings.config.notifications;
        let mut pending = lock(&self.notices);
        let current = now();
        let Some(oldest) = pending.values().min().copied() else {
            return Ok(());
        };
        let suppressed = notifications::suppressed(
            policy,
            self.focused.load(Ordering::Acquire),
            current,
            &settings.config.ui.datetime.timezone,
        );
        if suppressed.is_none() && !notifications::ready(policy, pending.len(), oldest, current) {
            return Ok(());
        }
        let mut ids: Vec<_> = pending.keys().copied().collect();
        ids.sort_unstable_by_key(|id| std::cmp::Reverse((pending[id], *id)));
        if suppressed.is_none() {
            ids.truncate(policy.aggregate_count.clamp(1, 100));
        }
        for id in &ids {
            pending.remove(id);
        }
        drop(pending);
        let articles = self.read(|db| {
            Ok(db
                .articles_by_id(&ids)?
                .into_iter()
                .filter(|a| !a.hidden && (a.read_at.is_none() || policy.allow_read))
                .collect::<Vec<_>>())
        })?;
        let Some(primary) = articles.first().map(|a| a.id) else {
            return Ok(());
        };
        let (result, reason) = if let Some(suppressed) = suppressed {
            ("suppressed", suppressed.reason())
        } else {
            let body = articles
                .iter()
                .map(|a| public_name(&a.entry.title))
                .collect::<Vec<_>>()
                .join("\n");
            let clicks = self.clicked.clone();
            let live_epoch = self.privacy_epoch.clone();
            let result = self.with_privacy_permission(epoch, |_| {
                let dispatched = perch_platform::notify_with_click("Perch", &body, move || {
                    let mut queued = lock(&clicks);
                    if live_epoch.load(Ordering::Acquire) == epoch {
                        queued.push(primary);
                    }
                });
                Ok(if dispatched.is_ok() {
                    "sent"
                } else {
                    "unavailable"
                })
            })?;
            (result, "Rule requested notification")
        };
        self.write(|db| {
            db.atomic(|db| {
                for article in articles {
                    db.record_notification(&Notification {
                        at: current,
                        article_id: article.id,
                        reason: reason.into(),
                        result: result.into(),
                    })?;
                }
                Ok(())
            })
        })
    }
}

pub(super) type AuthLocks = Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;

/// A bounded publication journal for durable feed edits. Request batches
/// capture a generation before reading subscriptions; unrelated edits don't
/// force another database read for every other feed in a large batch.
#[derive(Default)]
pub(super) struct FeedDispatchJournal {
    epoch: u64,
    recent: std::collections::VecDeque<(u64, i64)>,
}
impl FeedDispatchJournal {
    pub(super) fn changed(&mut self, id: i64) {
        self.epoch = self.epoch.saturating_add(1);
        if self.recent.len() >= 256 {
            self.recent.pop_front();
        }
        self.recent.push_back((self.epoch, id));
    }

    fn may_have_changed(&self, snapshot: u64, id: i64) -> bool {
        snapshot != self.epoch
            && (self
                .recent
                .front()
                .is_none_or(|(first, _)| snapshot.saturating_add(1) < *first)
                || self
                    .recent
                    .iter()
                    .rev()
                    .take_while(|(epoch, _)| *epoch > snapshot)
                    .any(|(_, changed)| *changed == id))
    }
}

struct JobContext {
    config: ConfigSet,
    live: Arc<Mutex<LiveConfig>>,
    feed_dispatch: Arc<Mutex<FeedDispatchJournal>>,
    feed_epoch: u64,
    db_path: PathBuf,
    admit: Arc<Admission>,
    oauth_locks: AuthLocks,
}

type OAuthRefresh<'a> = Option<(&'a config::Auth, String)>;
fn transport_options<'a>(
    set: &'a ConfigSet,
    feed: &Feed,
    force: bool,
    untrusted: bool,
    read_secret: impl Fn(&str) -> std::io::Result<String>,
) -> Result<(String, fetch::Options, OAuthRefresh<'a>)> {
    let network = &set.config.network;
    let mut url = feed.url.clone();
    let mut oauth = None;
    let mut sensitive = false;
    let auth = if let Some(id) = &feed.auth {
        let profile = set
            .config
            .auth
            .get(id)
            .ok_or_else(|| fail(6, "Unknown authentication profile."))?;
        if let Some(reference) = &profile.url_ref {
            url = read_secret(reference).map_err(|_| fail(6, "Private URL unavailable."))?;
            sensitive = true;
            let origin = url::Url::parse(&url)
                .map_err(|_| fail(6, "Invalid private URL."))?
                .origin()
                .ascii_serialization();
            if !profile.origins.iter().any(|allowed| {
                url::Url::parse(allowed).is_ok_and(|u| u.origin().ascii_serialization() == origin)
            }) {
                return Err(fail(6, "Private URL is outside the allowed origin."));
            }
        }
        let secret = read_secret(&profile.secret)
            .map_err(|_| fail(6, "Credential reference unavailable."))?;
        let auth = Auth::new(
            &profile.origins,
            &profile.kind,
            profile.username.as_deref(),
            profile.header.as_deref(),
            &secret,
        )?;
        if profile.kind == "oauth2" && profile.secret.starts_with("keyring:") {
            oauth = Some((profile, secret));
        }
        Some(auth)
    } else {
        None
    };
    let proxy = feed_validation::proxy(feed, set);
    let policy = feed_schedule::transport_policy(set, feed);
    let stable_cache = !sensitive
        && feed
            .settings
            .get(feed_schedule::POLICY)
            .and_then(Value::as_str)
            == Some(policy.to_hex().as_str());
    let options = fetch::Options {
        auth,
        force,
        proxy,
        last_modified: feed.last_modified.clone().filter(|_| stable_cache),
        etag: feed.etag.clone().filter(|_| stable_cache),
        ca_file: network.tls.ca_file.clone(),
        user_agent: network.user_agent.clone(),
        connect_timeout: configured_duration(&network.connect_timeout, 10_000),
        timeout: configured_duration(&network.timeout, 30_000),
        encoding: feed
            .settings
            .get("encoding")
            .and_then(Value::as_str)
            .map(str::to_owned),
        max_redirects: usize::from(network.redirects),
        sensitive,
        untrusted: untrusted
            || feed.settings.get("untrusted").and_then(Value::as_bool) == Some(true),
        ..fetch::Options::default()
    };
    Ok((url, options, oauth))
}

fn current_transport(live: &LiveConfig, started: &ConfigSet, feed: &Feed) -> Result<()> {
    let current = live.current();
    if live.is_recovery() || live.network_held() || current.config.general.offline {
        return Err(fail(
            7,
            "Network request deferred because the profile is offline or in recovery.",
        ));
    }
    if feed_schedule::transport_policy(started, feed)
        != feed_schedule::transport_policy(current, feed)
    {
        return Err(fail(
            7,
            "Network request deferred because transport or authentication settings changed.",
        ));
    }
    Ok(())
}

fn dispatch_ready(context: &JobContext, feed: &Feed, automatic: bool) -> Result<()> {
    let live = lock(&context.live);
    current_transport(&live, &context.config, feed)?;
    let at = now();
    if automatic && feed_schedule::decision(feed, live.current(), at).at > at {
        return Err(fail(7, "The next scheduled update is no longer due."));
    }
    Ok(())
}

async fn queued_feed_ready(context: &JobContext, feed: &Feed, automatic: bool) -> Result<()> {
    if feed.id <= 0 {
        return Ok(()); // Unpersisted discovery / initial fetch / image.
    }
    let needs_check = match context.feed_dispatch.try_lock() {
        Ok(journal) => journal.may_have_changed(context.feed_epoch, feed.id),
        Err(std::sync::TryLockError::WouldBlock) => true,
        Err(std::sync::TryLockError::Poisoned(error)) => error
            .into_inner()
            .may_have_changed(context.feed_epoch, feed.id),
    };
    if !needs_check {
        return Ok(());
    }
    let path = context.db_path.clone();
    let journal = context.feed_dispatch.clone();
    let live_config = context.live.clone();
    let before = feed.clone();
    let generation = context.feed_epoch;
    tokio::task::spawn_blocking(move || {
        // The edit holds the short publication lock until its DB write and
        // journal entry are both visible. No async thread waits on SQLite.
        let published = lock(&journal);
        if !published.may_have_changed(generation, before.id) {
            return Ok(());
        }
        let current = Store::reader(&path)
            .and_then(|db| db.feed(before.id))
            .map_err(|_| fail(7, "The queued subscription is no longer available."))?;
        if feed_schedule::transport_changed(&before, &current) {
            return Err(fail(
                7,
                "The queued subscription changed; the stale request was not sent.",
            ));
        }
        let at = now();
        if feed_schedule::retry_deadline(&current) > at
            || automatic
                && feed_schedule::decision(&current, lock(&live_config).current(), at).at > at
        {
            return Err(fail(7, "The edited subscription is no longer due."));
        }
        Ok(())
    })
    .await?
}

async fn fetch_with_context(
    context: &JobContext,
    feed: &Feed,
    force: bool,
    untrusted: bool,
    automatic: bool,
) -> Result<fetch::Fetch> {
    fetch_with_credentials(
        context,
        feed,
        force,
        untrusted,
        automatic,
        perch_platform::read_secret,
        perch_platform::save_secret,
    )
    .await
}

async fn fetch_with_credentials(
    context: &JobContext,
    feed: &Feed,
    force: bool,
    untrusted: bool,
    automatic: bool,
    read_secret: impl Fn(&str) -> std::io::Result<String>,
    save_secret: impl Fn(&str, &str) -> std::io::Result<()>,
) -> Result<fetch::Fetch> {
    if context.config.config.general.offline {
        return Err(fail(5, "Offline mode is enabled."));
    }
    queued_feed_ready(context, feed, automatic).await?;
    dispatch_ready(context, feed, automatic)?;
    let (url, mut options, oauth) =
        transport_options(&context.config, feed, force, untrusted, &read_secret)?;
    let result = {
        let _permit = context
            .admit
            .acquire(&url)
            .await
            .map_err(|_| fail(2, "Invalid subscription URL."))?;
        queued_feed_ready(context, feed, automatic).await?;
        dispatch_ready(context, feed, automatic)?;
        fetch::fetch(&url, &options).await?
    };
    // A server floor applies even to the immediate OAuth recovery path.
    // Persist this 401 unchanged so schedulers and explicit retry honor it.
    if result.status == 401
        && result.retry_after.is_none_or(|seconds| seconds == 0)
        && let Some((profile, used)) = oauth
        && let (Some(client_id), Some(token_url)) = (&profile.client_id, &profile.token_url)
    {
        let profile_lock = lock(&context.oauth_locks)
            .entry(profile.secret.clone())
            .or_default()
            .clone();
        let guard = profile_lock.lock().await;
        queued_feed_ready(context, feed, automatic).await?;
        dispatch_ready(context, feed, automatic)?;
        let current = read_secret(&profile.secret)
            .map_err(|_| fail(6, "Credential reference unavailable."))?;
        let serial = if current == used {
            let old: fetch::oauth::Tokens = serde_json::from_str(&current)
                .map_err(|_| fail(6, "Invalid stored OAuth credentials."))?;
            let client = fetch::oauth::Client::with_transport(client_id, token_url, &options)?;
            let tokens = client.refresh(&old).await?;
            queued_feed_ready(context, feed, automatic).await?;
            let serial = serde_json::to_string(&tokens)
                .map_err(|_| fail(6, "Could not encode refreshed OAuth credentials."))?;
            {
                let live = lock(&context.live);
                current_transport(&live, &context.config, feed)?;
                save_secret(&profile.secret, &serial)
                    .map_err(|_| fail(6, "Could not save refreshed OAuth credentials."))?;
            }
            serial
        } else {
            current
        };
        drop(guard);
        options.auth = Some(Auth::new(
            &profile.origins,
            &profile.kind,
            None,
            None,
            &serial,
        )?);
        options.force = true;
        let _permit = context
            .admit
            .acquire(&url)
            .await
            .map_err(|_| fail(2, "Invalid subscription URL."))?;
        queued_feed_ready(context, feed, automatic).await?;
        dispatch_ready(context, feed, automatic)?;
        return Ok(fetch::fetch(&url, &options).await?);
    }
    Ok(result)
}

async fn run_job(
    context: JobContext,
    feed: Feed,
    force: bool,
    automatic: bool,
) -> (Feed, Result<fetch::Fetch>, i64, i64, blake3::Hash) {
    let policy = feed_schedule::transport_policy(&context.config, &feed);
    let timer = Instant::now();
    let result = fetch_with_context(&context, &feed, force, false, automatic).await;
    (
        feed,
        result,
        now(),
        i64::try_from(timer.elapsed().as_millis()).unwrap_or(i64::MAX),
        policy,
    )
}

fn profile_date(zone: &str) -> chrono::NaiveDate {
    zone.parse::<chrono_tz::Tz>().map_or_else(
        |_| Local::now().date_naive(),
        |tz| Utc::now().with_timezone(&tz).date_naive(),
    )
}

fn automatic_date(name: &str) -> Option<chrono::NaiveDate> {
    let text = name.strip_prefix("auto-")?.strip_suffix(".db")?;
    let date = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    (date.format("%Y-%m-%d").to_string() == text).then_some(date)
}

fn byte_size(value: &str) -> Option<u64> {
    let end = value.find(|c: char| !c.is_ascii_digit())?;
    let val: u64 = value[..end].parse().ok()?;
    val.checked_mul(match &value[end..] {
        "B" => 1,
        "KiB" => 1024,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        _ => return None,
    })
}

#[cfg(test)]
#[path = "phase5_oauth_retry_tests.rs"]
mod oauth_retry_tests;

#[cfg(test)]
#[path = "engine_backup_tests.rs"]
mod backup_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn queued_feed_edits_recheck_the_durable_subscription_before_connecting() {
        use super::*;
        use std::{
            future::{Future, poll_fn},
            task::Poll,
        };
        for action in ["url", "pause", "manual", "remove"] {
            let temp = tempfile::tempdir().unwrap();
            let paths = Paths::resolve(&config::Options {
                config_dir: Some(temp.path().join("config")),
                data_dir: Some(temp.path().join("data")),
                ..Default::default()
            })
            .unwrap();
            fs::create_dir_all(&paths.config).unwrap();
            fs::write(
                paths.config.join("config.toml"),
                "[network.proxy]\nmode=\"off\"\n",
            )
            .unwrap();
            let engine = Engine::new(paths.clone(), false).unwrap();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let feed = engine
                .write(|db| {
                    let id = db.add_feed(&Feed {
                        url: format!("http://{}/feed", listener.local_addr()?),
                        ..Default::default()
                    })?;
                    Ok(db.feed(id)?)
                })
                .unwrap();
            let context = JobContext {
                admit: Arc::new(Admission::new(2, 1, Duration::ZERO)),
                ..engine.job_context()
            };
            let command = match action {
                "pause" => FeedCmd::Pause { id: feed.id },
                "remove" => FeedCmd::Remove {
                    id: feed.id,
                    permanent: false,
                    yes: false,
                },
                _ => FeedCmd::Edit {
                    id: feed.id,
                    url: (action == "url").then(|| format!("{}/new", feed.url)),
                    title: None,
                    folder: None,
                    pinned: None,
                    auth: None,
                    settings: if action == "manual" {
                        vec!["interval=\"manual\"".into()]
                    } else {
                        vec![]
                    },
                },
            };
            engine.runtime.block_on(async {
                let occupied = context.admit.acquire(&feed.url).await.unwrap();
                let mut waiting =
                    std::pin::pin!(fetch_with_context(&context, &feed, false, false, true));
                poll_fn(|cx| {
                    assert!(
                        waiting.as_mut().poll(cx).is_pending(),
                        "same-host permit was not held"
                    );
                    Poll::Ready(())
                })
                .await;
                let outcome = engine
                    .execute(Command::Feed(command), Format::Json, true, false)
                    .unwrap();
                assert_eq!(outcome.code, 0, "{action}: {}", outcome.stderr);
                drop(occupied);
                let error = waiting.await.unwrap_err();
                assert_eq!(error_code(&error), 7, "{action}: {error}");
                assert_eq!(
                    listener.accept().unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
                if action == "pause" {
                    assert!(
                        queued_feed_ready(&context, &feed, false).await.is_ok(),
                        "manual fetch remains allowed"
                    );
                }
            });
        }
    }

    #[test]
    fn dispatch_journal_ignores_unrelated_feeds_and_bounds_history() {
        use super::*;
        let mut journal = FeedDispatchJournal::default();
        journal.changed(80);
        assert!(!journal.may_have_changed(0, 7));
        assert!(journal.may_have_changed(0, 80));
        for id in 101..=400 {
            journal.changed(id);
        }
        assert_eq!(journal.recent.len(), 256);
        assert!(
            journal.may_have_changed(0, 7),
            "evicted history must be checked"
        );
        assert!(!journal.may_have_changed(journal.epoch, 400));
    }

    #[test]
    fn queued_same_host_request_does_not_connect_after_offline_reload() {
        use super::*;
        use std::{
            future::{Future, poll_fn},
            task::Poll,
        };
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(&config::Options {
            config_dir: Some(temp.path().join("config")),
            data_dir: Some(temp.path().join("data")),
            ..Default::default()
        })
        .unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(
            paths.config.join("config.toml"),
            "[network.proxy]\nmode=\"off\"\n",
        )
        .unwrap();
        let engine = Engine::new(paths.clone(), false).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let feed = Feed {
            url: format!("http://{}/feed", listener.local_addr().unwrap()),
            ..Default::default()
        };
        let context = JobContext {
            admit: Arc::new(Admission::new(2, 1, Duration::ZERO)),
            ..engine.job_context()
        };
        engine.runtime.block_on(async {
            let occupied = context.admit.acquire(&feed.url).await.unwrap();
            let mut waiting =
                std::pin::pin!(fetch_with_context(&context, &feed, false, false, false));
            poll_fn(|cx| {
                assert!(
                    waiting.as_mut().poll(cx).is_pending(),
                    "same-host permit was not held"
                );
                Poll::Ready(())
            })
            .await;
            fs::write(
                paths.config.join("config.toml"),
                "[general]\noffline=true\n[network.proxy]\nmode=\"off\"\n",
            )
            .unwrap();
            let timeout = Instant::now() + Duration::from_secs(4);
            while !engine.poll_config().unwrap() {
                assert!(Instant::now() < timeout);
                tokio::time::sleep(Duration::from_millis(125)).await;
            }
            assert!(engine.cancel_fetch.load(Ordering::Acquire));
            drop(occupied);
            let error = waiting.await.unwrap_err();
            assert_eq!(error_code(&error), 7);
            assert!(error.to_string().contains("offline"));
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        });
    }

    #[test]
    fn maintenance_honors_finite_feed_override_while_global_is_unlimited_and_offline() {
        use super::*;
        use perch_app::config::Options;
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(&Options {
            config_dir: Some(temp.path().join("config")),
            data_dir: Some(temp.path().join("data")),
            ..Options::default()
        })
        .unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(
            paths.config.join("config.toml"),
            "[general]\noffline=true\n[storage]\nretention=\"unlimited\"\n",
        )
        .unwrap();
        let engine = Engine::new(paths.clone(), false).unwrap();
        engine.ensure_database().unwrap();
        let expired = now() - 31 * 86_400_000;
        engine
            .write(|db| {
                let id = db.add_feed(&Feed {
                    url: "https://example.test/feed".into(),
                    settings: json!({"retention_days":30}),
                    ..Feed::default()
                })?;
                let entry = Entry {
                    title: "synthetic old item".into(),
                    url: "https://example.test/story".into(),
                    ..Entry::default()
                };
                let ids = db.ingest(id, &[entry], expired)?.new;
                db.change(&ids, &Change::Read(true), expired)?;
                Ok(())
            })
            .unwrap();
        let readonly = Engine::new(paths, true).unwrap();
        readonly.scheduled_tick().unwrap();
        assert_eq!(readonly.read(|db| Ok(db.article_ids()?.len())).unwrap(), 1);
        engine.scheduled_tick().unwrap();
        assert_eq!(engine.read(|db| Ok(db.article_ids()?.len())).unwrap(), 0);
    }

    #[test]
    fn rotation_only_selects_exact_dated_automatic_filenames() {
        assert!(super::automatic_date("auto-2026-12-16.db").is_some());
        for name in [
            "auto-test.db",
            "auto-2026-2-10.db",
            "some-auto-2026-12-16.db",
            "auto-2026-13-42.db",
            "auto-2026-12-16.db.bak",
            "auto-2026-12-16.sqlite",
        ] {
            assert!(super::automatic_date(name).is_none(), "{name}");
        }
    }
}
