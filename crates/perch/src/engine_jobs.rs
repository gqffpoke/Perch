//! Cooperative paths for the finite set of host-managed long operations.
use super::*;

use crate::{cli::BackgroundCmd, jobs::Progress};

pub(super) fn open_import_file(path: &std::path::Path) -> Result<fs::File> {
    let invalid = || {
        fail(
            2,
            "An import requires a local regular file, not a device, link or pipe.",
        )
    };
    // Windows device paths may be usable even if a metadata query succeeds.
    // Never hand a named pipe or an external network share to a job worker.
    #[cfg(windows)]
    if matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if !matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))
    ) {
        return Err(invalid());
    }
    let safe = |meta: &fs::Metadata| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            if meta.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        meta.file_type().is_file()
    };
    if !safe(&fs::symlink_metadata(path)?) {
        return Err(invalid());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Replacing the directory entry between stat and open cannot block the
        // reader in a FIFO opener. Recheck the actual opened handle below.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_FLAG_OPEN_REPARSE_POINT: inspect the link, never follow an
        // entry replaced by a reparse point between metadata and open.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    if !safe(&file.metadata()?) {
        return Err(invalid());
    }
    Ok(file)
}

impl Engine {
    pub(crate) fn execute_background(
        &self,
        command: BackgroundCmd,
        format: Format,
        work: &Progress,
    ) -> Result<Output> {
        work.check()?;
        if self.read_only || self.stopping() {
            return Err(storage::Error::Cancelled.into());
        }
        let writes = match &command {
            BackgroundCmd::Import(args) => !args.dry_run,
            BackgroundCmd::Search(_) | BackgroundCmd::Integrity => false,
            BackgroundCmd::Backup { .. } | BackgroundCmd::RuleApply { .. } => true,
        };
        if writes && self.in_recovery() {
            return Err(fail(
                3,
                "Configuration is invalid. Profile mutation is disabled.",
            ));
        }
        match command {
            BackgroundCmd::Import(args) => {
                if args.dry_run {
                    work.report(0, 1);
                    let result = self.import_observed(args, format, Some(work))?;
                    work.report(1, 1);
                    Ok(result)
                } else {
                    self.import_observed(args, format, Some(work))
                }
            }
            BackgroundCmd::Backup {
                path,
                include_history,
                include_ui_state,
            } => self.backup_observed(
                BackupCmd::Create {
                    path,
                    include_history,
                    include_ui_state,
                },
                format,
                Some(work),
            ),
            BackgroundCmd::RuleApply { articles, .. } => {
                self.apply_rules_job(articles, format, work)
            }
            BackgroundCmd::Search(args) => {
                work.report(0, 1);
                let result = self.search_observed(args, format, Some(work))?;
                work.check()?;
                work.report(1, 1);
                Ok(result)
            }
            BackgroundCmd::Integrity => {
                work.report(0, 1);
                self.read(|db| Ok(db.check_with_cancel(work.cancel.clone())?))?;
                work.check()?;
                work.report(1, 1);
                render(format, json!({"integrity":"ok"}))
            }
        }
    }

    fn apply_rules_job(
        &self,
        articles: Vec<i64>,
        format: Format,
        work: &Progress,
    ) -> Result<Output> {
        self.allow_work(Work::Large)?;
        let settings = self.settings();
        let rules = RuleSet::compile(&settings.rules).map_err(ConfigIssue::from_error)?;
        let clock = perch_core::Clock::new(now(), &settings.config.ui.datetime.timezone)
            .map_err(ConfigIssue::from_error)?;
        let timestamp = now();
        let changed = self.write(|db| {
            let all = if articles.is_empty() {
                db.article_ids()?
            } else {
                let mut ids = articles;
                ids.sort_unstable();
                ids.dedup();
                ids
            };
            let total = all.len();
            work.report(0, total);
            let items = all.into_iter().enumerate().map(|(index, id)| {
                // Evaluate within the transaction, including content and manual
                // overrides, without a second complete copy of the result set.
                let documents = db.documents(id, true)?;
                let manual = db.manual(id)?;
                let effects = rules
                    .evaluate_at(&documents, &manual, Trigger::Manual, &clock)
                    .map_err(|_| storage::Error::Invalid("Could not evaluate rules"))?;
                work.report(index + 1, total);
                Ok((id, effects))
            });
            Ok(db.apply_effects_observed(items, timestamp, true, work.cancel.clone())?)
        })?;
        render(format, json!({"changed":changed,"notified":0}))
    }
}
