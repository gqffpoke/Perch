use crate::{
    Error, MIGRATIONS, ProfileBackupOptions, Result, SCHEMA, Scalar, Store, feeds::sensitive,
    version,
};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
    params,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

const MAX_CONFIG: usize = 16 * 1024 * 1024;
type Files = BTreeMap<String, String>;
const UI_KEY: &str = "view-v1.json";
const MAX_UI: u64 = 64 * 1024;

fn safe_ui(contents: &str) -> Result<String> {
    if contents.len() as u64 > MAX_UI {
        return Err(Error::Invalid("UI layout is too large"));
    }
    let value: Value = serde_json::from_str(contents)?;
    let Some(obj) = value
        .as_object()
        .filter(|v| v.get("version") == Some(&Value::from(1)))
    else {
        return Err(Error::Invalid("Invalid UI layout version"));
    };
    for (name, v) in obj {
        let one_of = |names: &[&str]| v.as_str().is_some_and(|kind| names.contains(&kind));
        let valid = match name.as_str() {
            "version" => true,
            "focus" => one_of(&["feeds", "articles", "preview"]),
            "mode" => one_of(&["horizontal", "stacked", "two", "single"]),
            "sort" => one_of(&["fetched", "published", "title", "updated", "feed", "score"]),
            "sidebar" | "preview" | "status" | "guide" | "hide_empty" | "descending" => {
                v.is_boolean()
            }
            "density" | "side" | "right" | "bottom" | "offset" => v.as_u64().is_some(),
            "fixed_side" | "fixed_right" | "scope" | "feed" | "article_id" => {
                v.is_null() || v.as_u64().is_some()
            }
            _ => false,
        };
        if !valid {
            return Err(Error::Invalid("Unsupported property in UI layout"));
        }
    }
    Ok(serde_json::to_string(&value)?)
}

fn collect_ui(path: &Path) -> Result<Option<String>> {
    reject_link(path)?;
    if let Some(parent) = path.parent() {
        reject_link(parent)?;
    }
    if !path.try_exists()? {
        return Ok(None);
    }
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_UI {
        return Err(Error::Invalid("Unsafe UI layout file"));
    }
    safe_ui(&fs::read_to_string(path)?).map(Some)
}

pub(crate) fn has_secret(v: &Value) -> bool {
    match v {
        Value::Object(obj) => obj.iter().any(|(k, v)| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "secret"
                    | "authorization"
                    | "cookie"
                    | "token"
                    | "password"
                    | "url_ref"
                    | "refresh_token"
                    | "access_token"
                    | "client_secret"
                    | "api_key"
            ) && !v.is_null()
                && !v.as_str().is_some_and(|s| {
                    ["env:", "keyring:", "file:"]
                        .iter()
                        .any(|p| s.starts_with(p))
                })
                || has_secret(v)
        }),
        Value::String(s) => sensitive(s),
        Value::Array(items) => items.iter().any(has_secret),
        _ => false,
    }
}

fn safe_config(name: &str, contents: &str) -> Result<String> {
    let root = matches!(
        name,
        "config.toml" | "searches.toml" | "keymap.toml" | "rules.toml"
    );
    let theme = name
        .strip_prefix("themes/")
        .and_then(|s| s.strip_suffix(".toml"))
        .is_some_and(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        });
    if !(root || theme) || contents.len() > MAX_CONFIG {
        return Err(Error::Invalid("Invalid backup configuration path or size"));
    }
    let t: toml::Table = toml::from_str(contents)
        .map_err(|_| Error::Invalid("Cannot back up malformed configuration"))?;
    if has_secret(&serde_json::to_value(&t)?) {
        return Err(Error::Invalid(
            "Inline credentials are forbidden in profile backups",
        ));
    }
    // Exclude comments (which may contain credentials) from exported files.
    toml::to_string(&t).map_err(|_| Error::Invalid("Cannot encode profile configuration"))
}

// Do not traverse config symlinks or Windows junctions while collecting or
// restoring an archive. Editing a linked config is a separate, explicit operation.
fn reject_link(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let linked = metadata.is_symlink();
    if linked {
        return Err(Error::Invalid(
            "Backups require unlinked configuration paths",
        ));
    }
    Ok(())
}

fn collect(dir: &Path) -> Result<Files> {
    reject_link(dir)?;
    let mut files = Files::new();
    let mut names: Vec<String> = ["config.toml", "rules.toml", "searches.toml", "keymap.toml"]
        .into_iter()
        .map(String::from)
        .collect();
    let themes = dir.join("themes");
    reject_link(&themes)?;
    if themes.is_dir() {
        for file in fs::read_dir(themes)? {
            let file = file?;
            let name = file
                .file_name()
                .into_string()
                .map_err(|_| Error::Invalid("Invalid theme filename"))?;
            if name.ends_with(".toml") {
                names.push(format!("themes/{name}"));
            }
        }
    }
    let mut total = 0;
    for name in names {
        let path = dir.join(&name);
        reject_link(&path)?;
        if path.try_exists()? {
            let meta = fs::metadata(&path)?;
            if !meta.is_file() || meta.len() > MAX_CONFIG as u64 {
                return Err(Error::Invalid("Unsafe configuration file"));
            }
            let contents = safe_config(&name, &fs::read_to_string(path)?)?;
            total += contents.len();
            if total > MAX_CONFIG {
                return Err(Error::Invalid("Configuration too large for safe backup"));
            }
            files.insert(name, contents);
        }
    }
    Ok(files)
}

fn checked_files(db: &Connection) -> Result<Files> {
    let mut files = Files::new();
    let mut stmt = db.prepare("SELECT name,contents FROM profile_files")?;
    let mut rows = stmt.query([])?;
    let mut total = 0;
    while let Some(r) = rows.next()? {
        let name = r
            .get_ref(0)?
            .as_str()
            .map_err(|_| Error::Invalid("Invalid filename"))?;
        let contents = r
            .get_ref(1)?
            .as_str()
            .map_err(|_| Error::Invalid("Invalid backup contents"))?;
        total += contents.len();
        if total > MAX_CONFIG {
            return Err(Error::Invalid("Backup configuration too large"));
        }
        files.insert(
            name.to_owned(),
            if name == UI_KEY {
                safe_ui(contents)?
            } else {
                safe_config(name, contents)?
            },
        );
    }
    Ok(files)
}

pub(crate) fn validate(db: &Connection) -> Result<()> {
    if version(db)? != SCHEMA {
        return Err(Error::Invalid("Unsupported profile version"));
    }
    if db.scalar::<String,_>("PRAGMA integrity_check",[])?!="ok" ||
        db.prepare("PRAGMA foreign_key_check")?.exists([])? ||
        db.prepare("SELECT 1 FROM articles a LEFT JOIN article_states s ON s.article_id=a.id WHERE s.article_id IS NULL OR a.representative IS NULL OR s.acknowledged>a.revision LIMIT 1")?.exists([])? ||
        db.scalar::<bool,_>("SELECT (SELECT count(*) FROM feed_entries)<>(SELECT count(*) FROM article_search)
           OR (SELECT count(*) FROM feed_entries)<>(SELECT count(*) FROM short_search)",[])?{
        return Err(Error::Invalid("Profile integrity check failed"));
    }
    crate::order_keys::check(db)
}

fn copy(src: &Connection, dst: &mut Connection) -> Result<()> {
    copy_observed(src, dst, &AtomicBool::new(false), |_, _| {})
}

fn copy_observed(
    src: &Connection,
    dst: &mut Connection,
    cancel: &AtomicBool,
    mut report: impl FnMut(usize, usize),
) -> Result<()> {
    let backup = Backup::new(src, dst)?;
    let mut retries = 0;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let result = backup.step(1024)?;
        let progress = backup.progress();
        let pages = progress.pagecount.max(0);
        let done = pages.saturating_sub(progress.remaining.max(0));
        report(done as usize, pages as usize);
        match result {
            StepResult::Done => return Ok(()),
            StepResult::More => retries = 0,
            _ if retries < 50 => {
                std::thread::sleep(Duration::from_millis(50));
                retries += 1;
            }
            _ => return Err(Error::Invalid("Database busy; backup not completed")),
        }
    }
}

fn timestamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}
fn safety_path(path: &Path, kind: &str) -> PathBuf {
    path.with_file_name(format!(
        "{}.before-{kind}-{}.db",
        path.file_name().unwrap_or_default().to_string_lossy(),
        timestamp()
    ))
}

fn export(
    db: &Connection,
    path: &Path,
    files: Option<&Files>,
    include_history: bool,
) -> Result<()> {
    export_observed(
        db,
        path,
        files,
        include_history,
        Arc::new(AtomicBool::new(false)),
        ExportObserver {
            report: |_, _| {},
            mark: None,
        },
        || Ok(()),
    )
}

struct ExportObserver<F> {
    report: F,
    mark: Option<fn(&'static str)>,
}

fn export_observed<G>(
    db: &Connection,
    path: &Path,
    files: Option<&Files>,
    include_history: bool,
    cancel: Arc<AtomicBool>,
    observer: ExportObserver<impl FnMut(usize, usize)>,
    permit: impl FnOnce() -> Result<G>,
) -> Result<()> {
    let ExportObserver { mut report, mark } = observer;
    let stage = |name| {
        if let Some(mark) = mark {
            mark(name);
        }
    };
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    if path.try_exists()? {
        return Err(Error::Invalid("Backup already exists"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = NamedTempFile::new_in(parent)?;
    let mut units = 1;
    let write = (|| -> Result<()> {
        let mut dst = Connection::open(tmp.path())?;
        crate::order_keys::register(&dst)?;
        let stop = cancel.clone();
        dst.progress_handler(1000, Some(move || stop.load(Ordering::Acquire)))?;
        stage("sqlite_safety_copy_begin");
        copy_observed(db, &mut dst, &cancel, |done, pages| {
            units = pages.saturating_add(1);
            report(done, units);
        })?;
        stage("sqlite_safety_copy_complete");
        dst.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE; PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON;")?;
        if let Some(files) = files {
            let tx = dst.transaction()?;
            tx.execute("DELETE FROM profile_files", [])?;
            if !include_history {
                tx.execute_batch("DELETE FROM operations; DELETE FROM notification_history; DELETE FROM fetch_history;")?;
            }
            for (name, data) in files {
                tx.execute("INSERT INTO profile_files VALUES(?,?)", params![name, data])?;
            }
            tx.commit()?;
            dst.execute_batch(
                "INSERT INTO article_search(article_search) VALUES('optimize');
                INSERT INTO short_search(short_search) VALUES('optimize'); VACUUM;",
            )?;
            validate(&dst)?;
        } else {
            stage("sqlite_safety_integrity_begin");
            if dst.scalar::<String, _>("PRAGMA integrity_check", [])? != "ok" {
                return Err(Error::Invalid("Safety copy failed integrity check"));
            }
            stage("sqlite_safety_integrity_complete");
        }
        Ok(())
    })();
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    write?;
    #[cfg(test)]
    crate::fault::point(crate::fault::Fault::Backup)?;
    tmp.as_file().sync_all()?;
    {
        // The caller can supply a read of its current privacy policy coupled
        // to an RAII guard. Keep it through the final no-clobber publication,
        // not through the potentially lengthy snapshot copy, validation or fsync.
        let _permit = permit()?;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        tmp.persist_noclobber(path).map_err(|e| e.error)?;
    }
    sync_parent(path)?;
    stage("sqlite_safety_published");
    report(units, units);
    Ok(())
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn sync_parent(path: &Path) -> Result<()> {
    // Unix needs an explicit directory sync to persist the rename. Standard
    // Rust cannot sync directory handles on Windows; the underlying files are
    // flushed, and the marker protocol covers process termination.
    #[cfg(unix)]
    fs::File::open(parent_dir(path))?.sync_all()?;
    #[cfg(windows)]
    let _ = path;
    Ok(())
}

fn publish_marker(marker: &Path, safety: &Path) -> Result<()> {
    let basename = safety
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !s.contains(['/', '\\']) && !s.chars().any(char::is_control))
        .ok_or(Error::Invalid("Unsafe restore snapshot filename"))?;
    let mut tmp = NamedTempFile::new_in(parent_dir(marker))?;
    writeln!(tmp, "{basename}")?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(marker).map_err(|e| e.error)?;
    Ok(())
}

fn clear_marker(marker: &Path) -> Result<()> {
    fs::remove_file(marker)?;
    sync_parent(marker)
}

fn restore_file(path: &Path, contents: Option<&str>) -> Result<()> {
    if let Some(contents) = contents {
        install(path, contents)
    } else {
        match fs::remove_file(path) {
            Ok(()) => sync_parent(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

fn verify_file(path: &Path, expected: Option<&str>) -> Result<()> {
    reject_link(path)?;
    match expected {
        Some(expected) if fs::read_to_string(path)? == expected => Ok(()),
        None if !path.try_exists()? => Ok(()),
        _ => Err(Error::Invalid("Restored configuration verification failed")),
    }
}
pub(crate) fn safety_copy(
    db: &Connection,
    path: &Path,
    kind: &str,
    mark: Option<fn(&'static str)>,
) -> Result<()> {
    export_observed(
        db,
        &safety_path(path, kind),
        None,
        true,
        Arc::new(AtomicBool::new(false)),
        ExportObserver {
            report: |_, _| {},
            mark,
        },
        || Ok(()),
    )
}

fn stage_config(files: &Files) -> Result<tempfile::TempDir> {
    let staging = tempfile::tempdir()?;
    for (name, contents) in files.iter().filter(|(name, _)| name.as_str() != UI_KEY) {
        install(&staging.path().join(name), contents)?;
    }
    Ok(staging)
}

fn install(path: &Path, contents: &str) -> Result<()> {
    let dir = path
        .parent()
        .ok_or(Error::Invalid("Invalid configuration path"))?;
    fs::create_dir_all(dir)?;
    reject_link(path)?;
    reject_link(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(contents.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    sync_parent(path)
}

fn compatible(db: &Connection) -> Result<()> {
    let v = version(db)?;
    if v == 0 {
        return Err(Error::Invalid("Backup has no schema"));
    }
    let expected = Connection::open_in_memory()?;
    for migration in MIGRATIONS.iter().take(v as usize) {
        expected.execute_batch(migration)?;
    }
    let ddl = |c: &Connection| -> Result<Vec<String>> {
        Ok(c.prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY type,name")?
            .query_map([],|row|row.get(0))?.collect::<rusqlite::Result<_>>()?)
    };
    if ddl(db)? != ddl(&expected)? {
        return Err(Error::Invalid("Unexpected backup schema"));
    }
    Ok(())
}

impl Store {
    /// Make a standalone, verified database snapshot, excluding ephemeral history.
    ///
    /// # Errors
    /// Never replaces an existing file. Reports I/O and integrity failures.
    pub fn backup(&self, path: impl AsRef<Path>) -> Result<()> {
        export(&self.db, path.as_ref(), Some(&Files::new()), false)
    }

    /// Include allowlisted TOML configuration files; never copy secrets or caches.
    ///
    /// # Errors
    /// Rejects inline secrets, invalid files, existing destinations or I/O failure.
    pub fn backup_profile(
        &self,
        path: impl AsRef<Path>,
        config_dir: impl AsRef<Path>,
    ) -> Result<()> {
        self.backup_profile_with_options(path, config_dir, ProfileBackupOptions::default())
    }

    /// Core profile data plus separately opted-in history and a validated layout state.
    ///
    /// # Errors
    /// Unrecognized layout values, symbolic links or other invalid source or
    /// destination data fail closed. See [Self::backup_profile].
    pub fn backup_profile_with_options(
        &self,
        path: impl AsRef<Path>,
        config_dir: impl AsRef<Path>,
        options: ProfileBackupOptions<'_>,
    ) -> Result<()> {
        self.backup_profile_observed(
            path,
            config_dir,
            options,
            Arc::new(AtomicBool::new(false)),
            |_, _| {},
        )
    }

    /// Create the same protected SQLite profile snapshot, reporting copied page
    /// units and one final unit for validation and the no-clobber publication.
    ///
    /// # Errors
    /// Returns [Error::Cancelled] before publication or the normal backup errors.
    pub fn backup_profile_observed(
        &self,
        path: impl AsRef<Path>,
        config_dir: impl AsRef<Path>,
        options: ProfileBackupOptions<'_>,
        cancel: Arc<AtomicBool>,
        report: impl FnMut(usize, usize),
    ) -> Result<()> {
        self.backup_profile_guarded(path, config_dir, options, cancel, report, |_| Ok(()))
    }

    /// Prepare and validate a profile snapshot, then acquire a publication
    /// permit. The callback receives a temporary directory containing the exact
    /// sanitized TOML entries to be archived, not the live configuration. The
    /// permit token remains live through the final no-clobber rename. On
    /// refusal the staged archive is removed without being published.
    ///
    /// # Errors
    /// Returns the gate's error, [Error::Cancelled], or ordinary backup errors.
    pub fn backup_profile_guarded<G>(
        &self,
        path: impl AsRef<Path>,
        config_dir: impl AsRef<Path>,
        options: ProfileBackupOptions<'_>,
        cancel: Arc<AtomicBool>,
        report: impl FnMut(usize, usize),
        permit: impl FnOnce(&Path) -> Result<G>,
    ) -> Result<()> {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let mut files = collect(config_dir.as_ref())?;
        if let Some(path) = options.ui_state
            && let Some(view) = collect_ui(path)?
        {
            files.insert(UI_KEY.into(), view);
        }
        export_observed(
            &self.db,
            path.as_ref(),
            Some(&files),
            options.include_history,
            cancel,
            ExportObserver { report, mark: None },
            || {
                let staging = stage_config(&files)?;
                permit(staging.path())
            },
        )
    }

    /// Verify the integrity and configuration of an existing archive without
    /// replacing any live data. The verifier receives the same sanitized
    /// configuration staging used by profile restore. The callback must not
    /// edit the provided directory.
    ///
    /// # Errors
    /// Returns integrity, file validation, staging or verifier errors.
    pub fn check_profile_backup(&self, verify: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        self.read_snapshot(|db| {
            db.check()?;
            let files = checked_files(&db.db)?;
            let staging = stage_config(&files)?;
            verify(staging.path())
        })
    }

    /// Restore only the database, after making a separate safety copy.
    ///
    /// # Errors
    /// Requires exclusive profile ownership; rejects incompatible backups.
    pub fn restore(&self, path: impl AsRef<Path>) -> Result<()> {
        self.import_snapshot(path.as_ref(), None, None, |_| Ok(()))
    }

    /// Restore the database and bundled configuration. Existing configuration is backed up.
    ///
    /// # Errors
    /// Fails closed on unexpected paths, schema changes or I/O failures.
    pub fn restore_profile(
        &self,
        path: impl AsRef<Path>,
        config_dir: impl AsRef<Path>,
    ) -> Result<()> {
        self.restore_profile_checked(path, config_dir, |_| Ok(()))
    }

    /// Validate the staged configuration semantically before replacing any live data.
    /// The callback may read, but must not change, the temporary directory.
    ///
    /// # Errors
    /// A callback error or a failure described by [Self::restore_profile] aborts restore.
    pub fn restore_profile_checked(
        &self,
        path: impl AsRef<Path>,
        config_dir: impl AsRef<Path>,
        verify: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        self.restore_profile_with_state_checked(path, config_dir, None, verify)
    }

    /// Restore configuration and optionally an archived UI layout to a separate state path.
    /// A missing layout in the archive leaves any target layout untouched.
    ///
    /// # Errors
    /// Existing malformed layout and the failures described by [Self::restore_profile_checked].
    pub fn restore_profile_with_state_checked(
        &self,
        path: impl AsRef<Path>,
        config_dir: impl AsRef<Path>,
        ui_state: Option<&Path>,
        verify: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        self.import_snapshot(path.as_ref(), Some(config_dir.as_ref()), ui_state, verify)
    }

    fn import_snapshot(
        &self,
        path: &Path,
        config: Option<&Path>,
        ui_state: Option<&Path>,
        verify: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        if self.restore_incomplete.get() {
            return Err(Error::RestoreInterrupted);
        }
        Self::reject_pending_restore(&self.path)?;
        if self.readonly
            || !self.db.is_autocommit()
            || path.canonicalize()? == self.path.canonicalize()?
        {
            return Err(Error::Invalid("Invalid restore target"));
        }
        let guarded = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        guarded.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")?;
        compatible(&guarded)?;
        // An old archive can require a migration and an additional safety
        // copy. Own the whole staging directory so neither scratch file leaks.
        let staged = tempfile::tempdir_in(parent_dir(&self.path))?;
        let staged_db = staged.path().join("restore.db");
        copy(&guarded, &mut Connection::open(&staged_db)?)?;
        drop(guarded);
        let snapshot = Self::open(&staged_db)?;
        snapshot.check()?;
        let files = checked_files(&snapshot.db)?;
        snapshot.db.execute("DELETE FROM profile_files", [])?;
        let before = safety_path(&self.path, "restore");
        let mut changes = Vec::new();
        if let Some(dir) = config {
            let scratch = stage_config(&files)?;
            verify(scratch.path())?;
            let mut original = collect(dir)?;
            if let Some(path) = ui_state
                && let Some(archived) = files.get(UI_KEY)
            {
                let old = collect_ui(path)?;
                if let Some(old) = old.as_ref() {
                    original.insert(UI_KEY.into(), old.clone());
                }
                changes.push((path.to_path_buf(), old, Some(archived)));
            }
            export(&self.db, &before, Some(&original), true)?;
            for name in original
                .keys()
                .chain(files.keys().filter(|n| !original.contains_key(*n)))
                .filter(|n| n.as_str() != UI_KEY)
            {
                let target = dir.join(name);
                reject_link(&target)?;
                if let Some(parent) = target.parent() {
                    reject_link(parent)?;
                }
                let old = if target.try_exists()? {
                    Some(fs::read_to_string(&target)?)
                } else {
                    None
                };
                changes.push((target, old, files.get(name)));
            }
        } else {
            export(&self.db, &before, None, true)?;
        }
        let mut destination = Connection::open(&self.path)?;
        crate::order_keys::register(&destination)?;
        destination.execute_batch("PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;")?;
        let marker = Self::restore_marker_path(&self.path);
        publish_marker(&marker, &before)?;
        self.restore_incomplete.set(true);
        if sync_parent(&marker).is_err() {
            return Err(Error::RestoreInterrupted);
        }

        let mut attempted_files = 0;
        let mut attempted_db = false;
        let result = (|| {
            for (p, _, data) in &changes {
                // Rename can succeed even if syncing the containing directory fails.
                attempted_files += 1;
                #[cfg(test)]
                crate::fault::point(crate::fault::Fault::Settings)?;
                restore_file(p, data.map(String::as_str))?;
            }
            #[cfg(test)]
            crate::fault::point(crate::fault::Fault::Restore)?;
            attempted_db = true;
            copy(&snapshot.db, &mut destination)?;
            validate(&destination)?;
            for (p, _, data) in &changes {
                verify_file(p, data.map(String::as_str))?;
            }
            self.db.flush_prepared_statement_cache();
            self.check()
        })();

        if let Err(original) = result {
            let mut restored = true;
            // Attempt every compensation even if one file cannot be rolled back.
            for (p, old, _) in changes[..attempted_files].iter().rev() {
                let one = (|| {
                    #[cfg(test)]
                    crate::fault::point(crate::fault::Fault::Rollback)?;
                    restore_file(p, old.as_deref())?;
                    verify_file(p, old.as_deref())
                })();
                restored &= one.is_ok();
            }
            if attempted_db {
                let one = (|| {
                    let safety =
                        Connection::open_with_flags(&before, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                    copy(&safety, &mut destination)?;
                    validate(&destination)
                })();
                restored &= one.is_ok();
            }
            if !restored || clear_marker(&marker).is_err() {
                return Err(Error::RestoreInterrupted);
            }
            self.restore_incomplete.set(false);
            return Err(original);
        }
        clear_marker(&marker).map_err(|_| Error::RestoreInterrupted)?;
        self.restore_incomplete.set(false);
        Ok(())
    }
}

#[cfg(test)]
mod observed_tests {
    use super::*;

    #[test]
    fn stopping_an_online_backup_does_not_publish_a_partial_archive() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("source.db");
        let db = Store::open(&source)?;
        let out = temp.path().join("snapshot.db");
        let config = temp.path().join("config");
        std::fs::create_dir(&config)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut calls = 0usize;
        let result = db.backup_profile_observed(
            &out,
            &config,
            ProfileBackupOptions::default(),
            stop.clone(),
            |done, total| {
                assert!(total > done);
                calls += 1;
                stop.store(true, Ordering::Release);
            },
        );
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(calls, 1);
        assert!(!out.exists());
        db.check()?;
        db.backup_profile(&out, &config)?;
        Store::reader(out)?.check()
    }
}
