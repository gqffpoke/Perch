//! Layered configuration, cross-file validation, safe editing, and hot reload.
//!
//! A missing optional file means defaults. Changes to related files are
//! validated together and published as a single immutable generation.
//!
//!     let dir = tempfile::tempdir()?;
//!     let mut live = perch_app::config::LiveConfig::open(dir.path());
//!     assert_eq!(live.current().config.refresh.interval_ms(), Some(900_000));
//!     assert!(live.error().is_none());
//!     assert!(!live.poll()?);
//!     # Ok::<(), Box<dyn std::error::Error>>(())

mod edit;
mod model;
mod paths;
mod validate;

pub use edit::{Edit, edit_with, init};
pub use model::*;
pub use paths::{Options, Paths};
use perch_core::Rule;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use thiserror::Error;
pub use validate::{duration_ms, size_bytes};

const FILENAMES: [&str; 4] = ["config.toml", "rules.toml", "searches.toml", "keymap.toml"];
const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_SNAPSHOT: usize = 16 * 1024 * 1024;

/// Application configuration result.
pub type Result<T> = std::result::Result<T, Error>;
/// Errors never include raw TOML lines, tokens, or the contents of invalid values.
#[derive(Debug, Error)]
pub enum Error {
    /// Filesystem operation failed.
    #[error("configuration I/O: {0}")]
    Io(#[from] std::io::Error),
    /// Schema, version, or cross-file mismatch.
    #[error("{0}")]
    Invalid(String),
    /// Another editor saved data first.
    #[error("file changed outside Perch; reload before saving")]
    Conflict,
    /// Effective settings cannot be encoded.
    #[error("cannot serialize settings: {0}")]
    Encoding(#[from] toml::ser::Error),
}
impl Error {
    fn invalid(s: impl Into<String>) -> Self {
        Self::Invalid(s.into())
    }
}
fn ensure(valid: bool, message: impl Into<String>) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err(Error::invalid(message))
    }
}
/// Complete snapshot. Reloading never swaps individual files piecemeal.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ConfigSet {
    /// Effective configuration with inheritance resolved.
    pub config: Config,
    /// Rules in file order.
    pub rules: Vec<Rule>,
    /// Named virtual feeds.
    pub searches: Vec<SavedSearch>,
    /// Context, key, and action mapping.
    pub keymap: Keymap,
    /// Named theme overrides.
    pub themes: BTreeMap<String, Theme>,
    #[serde(skip)]
    sources: BTreeMap<String, String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RulesFile {
    #[serde(default = "version")]
    schema_version: u32,
    #[serde(default)]
    rules: Vec<Rule>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchesFile {
    #[serde(default = "version")]
    schema_version: u32,
    #[serde(default)]
    searches: Vec<SavedSearch>,
}
fn version() -> u32 {
    1
}

/// JSON Schema for config.toml, generated from the types used by the loader.
pub fn schema() -> Value {
    schemars::schema_for!(Config).to_value()
}
/// Standalone JSON Schemas for every supported file category.
pub fn schemas() -> BTreeMap<&'static str, Value> {
    BTreeMap::from([
        ("config", schema()),
        ("rules", schemars::schema_for!(RulesFile).to_value()),
        ("searches", schemars::schema_for!(SearchesFile).to_value()),
        ("keymap", schemars::schema_for!(Keymap).to_value()),
        ("theme", schemars::schema_for!(Theme).to_value()),
    ])
}
/// All non-null defaults in TOML format.
///
/// # Errors
/// Returns the serializer error if a type cannot be encoded.
pub fn defaults() -> Result<String> {
    Ok(toml::to_string_pretty(&Config::default())?)
}

fn parse<T: serde::de::DeserializeOwned>(path: &Path, s: &str) -> Result<T> {
    toml::from_str(s).map_err(|err: toml::de::Error| {
        let offset = err.span().map_or(0, |p| p.start);
        let prefix = s.get(..offset).unwrap_or("");
        let line = prefix.matches('\n').count() + 1;
        let col = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        // serde's unknown-field list is useful, but a generic parse error
        // can echo the malformed value. Never include the source itself.
        let msg = err.message();
        let reason = if msg.starts_with("unknown field ") || msg.starts_with("missing field ") {
            msg.lines()
                .next()
                .unwrap_or("invalid field")
                .chars()
                .filter(|c| !c.is_control())
                .take(400)
                .collect::<String>()
        } else {
            "invalid TOML syntax, type or value".to_owned()
        };
        Error::invalid(format!("{}:{line}:{col}: {reason}", path.display()))
    })
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    let mut s = String::new();
    // Reject devices, directories, and FIFOs before opening: opening a FIFO
    // for reading may wait indefinitely for a writer.
    let metadata = match fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if path.is_symlink() {
                return Err(Error::invalid(format!(
                    "{}: broken symbolic link",
                    path.display()
                )));
            }
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
        Ok(metadata) => metadata,
    };
    ensure(metadata.is_file(), "expected a regular configuration file")?;
    ensure(
        metadata.len() <= MAX_FILE,
        "configuration file too large (4 MiB maximum)",
    )?;
    let f = fs::File::open(path)?;
    ensure(
        f.metadata()?.is_file(),
        "expected a regular configuration file",
    )?;
    f.take(MAX_FILE + 1).read_to_string(&mut s)?;
    ensure(
        s.len() as u64 <= MAX_FILE,
        "configuration file too large (4 MiB maximum)",
    )?;
    Ok(Some(s))
}

// Capture only small configuration files. Content comparisons avoid missing
// several in-place writes sharing a filesystem timestamp.
#[derive(Debug, Default, PartialEq, Eq)]
struct Snapshot {
    files: BTreeMap<PathBuf, Option<String>>,
    bytes: usize,
}
impl Snapshot {
    fn record(&mut self, path: PathBuf, value: Option<String>) -> Result<()> {
        let len = value.as_ref().map_or(0, String::len);
        let old_len = self
            .files
            .get(&path)
            .and_then(Option::as_ref)
            .map_or(0, String::len);
        let sum = self.bytes - old_len + len;
        ensure(
            sum <= MAX_SNAPSHOT,
            "configuration family too large (16 MiB maximum)",
        )?;
        self.files.insert(path, value);
        self.bytes = sum;
        Ok(())
    }
    fn read(&mut self, path: PathBuf, overlay: Option<(&Path, &str)>) -> Result<()> {
        let value = if let Some(candidate) = overlay.filter(|(p, _)| p == &path) {
            Some(candidate.1.into())
        } else {
            read_optional(&path)?
        };
        self.record(path, value)
    }
    fn capture(dir: &Path, overlay: Option<(&Path, &str)>) -> Result<Self> {
        let mut snapshot = Self::default();
        for file in FILENAMES {
            let path = dir.join(file);
            snapshot.read(path, overlay)?;
        }
        let themes = dir.join("themes");
        if themes.try_exists()? {
            for item in fs::read_dir(themes)? {
                let path = item?.path();
                if path.extension().is_some_and(|x| x == "toml") {
                    ensure(snapshot.files.len() < 260, "too many theme files")?;
                    snapshot.read(path, overlay)?;
                }
            }
        }
        if let Some((path, value)) = overlay.filter(|(p, _)| !snapshot.files.contains_key(*p)) {
            snapshot.record(path.to_path_buf(), Some(value.into()))?;
        }
        let mut path = dir.join(FILENAMES[0]);
        for _ in 0..16 {
            let Some(text) = snapshot.files.get(&path).and_then(|s| s.as_deref()) else {
                break;
            };
            let Some(base) = toml::from_str::<toml::Table>(text)
                .ok()
                .and_then(|t| t.get("extends").and_then(|s| s.as_str()).map(PathBuf::from))
            else {
                break;
            };
            path = path.parent().unwrap_or(dir).join(base);
            if snapshot.files.contains_key(&path) {
                break;
            }
            snapshot.read(path.clone(), overlay)?;
        }
        Ok(snapshot)
    }
    fn text(&self, path: &Path) -> &str {
        self.files
            .get(path)
            .and_then(|s| s.as_deref())
            .unwrap_or_default()
    }
    fn config(
        &self,
        path: &Path,
        depth: usize,
        sources: &mut BTreeMap<String, String>,
    ) -> Result<toml::Table> {
        ensure(
            depth < 16,
            "config.toml: inheritance cycle or chain longer than 16",
        )?;
        let source = self.text(path);
        let parsed: Config = parse(path, source)?;
        ensure(
            parsed.schema_version == 1,
            "unsupported config.toml version",
        )?;
        let mut own: toml::Table = parse(path, source)?;
        own.remove("extends");
        if let Some(base) = parsed.extends {
            let base = path.parent().unwrap_or(Path::new("")).join(base);
            ensure(
                self.files.get(&base).is_some_and(Option::is_some),
                format!("missing base configuration: {}", base.display()),
            )?;
            let mut merged = self.config(&base, depth + 1, sources)?;
            record_sources(sources, &own, "", &path.to_string_lossy());
            merge(&mut merged, own);
            Ok(merged)
        } else {
            record_sources(sources, &own, "", &path.to_string_lossy());
            Ok(own)
        }
    }
    fn validate(&self, dir: &Path) -> Result<ConfigSet> {
        let mut sources = BTreeMap::new();
        let mut config: Config = self
            .config(&dir.join(FILENAMES[0]), 0, &mut sources)?
            .try_into()
            .map_err(|_| Error::invalid("invalid inherited settings"))?;
        if let Ok(level) = std::env::var("PERCH_LOG") {
            config.logging.level = level;
            sources.insert("logging.level".into(), "PERCH_LOG".into());
        }
        let path = dir.join(FILENAMES[1]);
        let rules: RulesFile = parse(&path, self.text(&path))?;
        let path = dir.join(FILENAMES[2]);
        let searches: SearchesFile = parse(&path, self.text(&path))?;
        ensure(
            rules.schema_version == 1 && searches.schema_version == 1,
            "unsupported rules/searches schema_version",
        )?;
        let path = dir.join(FILENAMES[3]);
        let keymap: Keymap = parse(&path, self.text(&path))?;
        let mut themes = BTreeMap::new();
        for (path, source) in &self.files {
            if path.parent().is_some_and(|p| p == dir.join("themes"))
                && let Some(s) = source
            {
                let name = path
                    .file_stem()
                    .and_then(|x| x.to_str())
                    .ok_or_else(|| Error::invalid("invalid theme filename"))?;
                themes.insert(name.into(), parse(path, s)?);
            }
        }
        let result = ConfigSet {
            config,
            rules: rules.rules,
            searches: searches.searches,
            keymap,
            themes,
            sources,
        };
        result.validate()?;
        Ok(result)
    }
}
fn record_sources(
    out: &mut BTreeMap<String, String>,
    table: &toml::Table,
    prefix: &str,
    source: &str,
) {
    for (name, value) in table {
        // Dots, quotation marks and other special characters in filenames
        // and user keys are escaped rather than confused with a path separator.
        let component = if name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            name.clone()
        } else {
            serde_json::Value::String(name.clone()).to_string()
        };
        let key = format!("{prefix}{component}");
        if let Some(nested) = value.as_table() {
            out.remove(&key);
            record_sources(out, nested, &format!("{key}."), source);
        } else {
            let descendants = format!("{key}.");
            let overridden: Vec<_> = out
                .range(descendants.clone()..)
                .take_while(|(field, _)| field.starts_with(&descendants))
                .map(|(field, _)| field.clone())
                .collect();
            for field in overridden {
                out.remove(&field);
            }
            out.insert(key, source.into());
        }
    }
}
fn merge(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(table)) => {
                merge(existing, table)
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}
impl ConfigSet {
    /// Origin of a dotted leaf key, a config file or the overriding environment
    /// variable. A missing key uses the compiled defaults. This display data is
    /// intentionally excluded when serializing the configuration set.
    pub fn source_of(&self, dotted: &str) -> &str {
        self.sources
            .get(dotted)
            .map_or("built-in defaults", String::as_str)
    }

    /// Stored origins for explicitly configured leaf keys, excluding defaults.
    pub fn sources(&self) -> &BTreeMap<String, String> {
        &self.sources
    }

    /// Load and validate all files, without creating files or directories.
    ///
    /// # Errors
    /// Returns the first I/O, parsing, inheritance or validation failure.
    pub fn load(dir: &Path) -> Result<Self> {
        Snapshot::capture(dir, None)?.validate(dir)
    }
}

/// Debounced, content-based watcher with distinct candidate and active generations.
/// Application hosts must stage first and publish only after durable policy updates.
pub struct LiveConfig {
    dir: PathBuf,
    current: ConfigSet,
    generation: u64,
    pending: Option<Pending>,
    error: Option<String>,
    recovery: bool,
    seen: Option<Snapshot>,
    changed_at: Option<Instant>,
    checked_at: Instant,
    network_held: bool,
    privacy_held: bool,
}

struct Pending {
    set: ConfigSet,
    retry_at: Instant,
    failures: u32,
    privacy_required: bool,
}

fn stricter_privacy(current: &ConfigSet, candidate: &ConfigSet) -> bool {
    current.config.auth.iter().any(|(name, before)| {
        before.store_content
            && candidate
                .config
                .auth
                .get(name)
                .is_none_or(|after| !after.store_content)
    })
}

fn changed_auth(current: &ConfigSet, candidate: &ConfigSet) -> bool {
    current.config.auth.iter().any(|(name, before)| {
        candidate.config.auth.get(name).is_none_or(|after| {
            serde_json::to_value(before).ok() != serde_json::to_value(after).ok()
        })
    })
}

impl LiveConfig {
    /// Start in recovery mode with offline defaults when any file is invalid.
    pub fn open(dir: &Path) -> Self {
        let seen = Snapshot::capture(dir, None);
        let mut cfg = Self {
            dir: dir.into(),
            current: ConfigSet::default(),
            generation: 0,
            pending: None,
            error: None,
            recovery: false,
            seen: None,
            changed_at: None,
            checked_at: Instant::now(),
            network_held: false,
            privacy_held: false,
        };
        match seen.and_then(|snapshot| {
            let result = snapshot.validate(dir);
            cfg.seen = Some(snapshot);
            result
        }) {
            Ok(active) => {
                cfg.current = active;
                cfg.generation = 1;
            }
            Err(err) => {
                cfg.error = Some(err.to_string());
                cfg.recovery = true;
                cfg.current.config.general.offline = true;
                cfg.current.config.refresh.startup = false;
                cfg.current.config.refresh.interval = "manual".into();
                cfg.current.config.storage.retention = "unlimited".into();
            }
        }
        cfg
    }

    /// True only before the first valid configuration has been activated.
    pub fn is_recovery(&self) -> bool {
        self.recovery
    }

    /// Last active generation, never a partially applied candidate.
    pub fn current(&self) -> &ConfigSet {
        &self.current
    }

    /// Zero in initial recovery; otherwise increases only on activation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Most recent file or application diagnostic.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// A validated restrictive change blocks network dispatch before activation.
    /// Removing or invalidating a file does not silently lift a latched hold.
    pub fn network_held(&self) -> bool {
        self.network_held
    }

    /// Existing content may not be shown until its policy cleanup is committed.
    pub fn privacy_held(&self) -> bool {
        self.privacy_held
    }

    /// Whether a validated candidate is awaiting side effects or retry.
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether the current candidate needs a writer to enforce a restriction.
    pub fn needs_privacy_write(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.privacy_required)
    }

    /// Candidate settings eligible for the next application attempt.
    pub fn ready_candidate(&self) -> Option<&ConfigSet> {
        self.pending
            .as_ref()
            .filter(|p| Instant::now() >= p.retry_at)
            .map(|p| &p.set)
    }

    /// Resample files immediately before an external durable commit.
    ///
    /// # Errors
    /// Returns an error when the bundle can no longer be read.
    pub fn candidate_still_on_disk(&self) -> Result<bool> {
        Ok(self.pending.is_some()
            && self.seen.as_ref() == Some(&Snapshot::capture(&self.dir, None)?))
    }

    /// Activate the staged settings after successful side effects. Callers that
    /// manage external policy must serialize this with their application attempt.
    pub fn activate_candidate(&mut self) -> bool {
        let Some(pending) = self.pending.take() else {
            return false;
        };
        self.current = pending.set;
        self.generation = self.generation.saturating_add(1);
        self.recovery = false;
        self.error = None;
        self.network_held = false;
        self.privacy_held = false;
        true
    }

    /// Keep the candidate and both holds, delaying retries up to four seconds.
    /// Returns true when the diagnostic is new and should be displayed once.
    pub fn application_failed(&mut self, message: String) -> bool {
        if let Some(pending) = self.pending.as_mut() {
            let delay = 250_u64.saturating_mul(1 << pending.failures.min(4));
            pending.failures = pending.failures.saturating_add(1);
            pending.retry_at = Instant::now() + Duration::from_millis(delay.min(4_000));
        }
        let changed = self.error.as_deref() != Some(message.as_str());
        self.error = Some(message);
        changed
    }

    /// Observe a stable, valid candidate without changing the active generation.
    /// A newer file bundle supersedes an older pending application attempt.
    ///
    /// # Errors
    /// Reports unreadable or invalid configuration without lifting safety holds.
    pub fn observe(&mut self) -> Result<bool> {
        self.observe_at(Instant::now())
    }

    /// Convenience polling for consumers with no durable application effects.
    ///
    /// # Errors
    /// Reports unreadable or invalid configuration and retains the active set.
    pub fn poll(&mut self) -> Result<bool> {
        self.poll_at(Instant::now())
    }

    fn poll_at(&mut self, now: Instant) -> Result<bool> {
        self.observe_at(now)?;
        Ok(self.pending.as_ref().is_some_and(|p| now >= p.retry_at) && self.activate_candidate())
    }

    fn observe_at(&mut self, now: Instant) -> Result<bool> {
        if now.duration_since(self.checked_at) < Duration::from_millis(100) {
            return Ok(false);
        }
        self.checked_at = now;
        let snapshot = match Snapshot::capture(&self.dir, None) {
            Ok(snapshot) => snapshot,
            Err(e) => {
                self.seen = None;
                self.pending = None;
                self.error = Some(e.to_string());
                return Err(e);
            }
        };
        if self.seen.as_ref() != Some(&snapshot) {
            self.pending = None;
            self.seen = Some(snapshot);
            self.changed_at = Some(now);
            return Ok(false);
        }
        if !self
            .changed_at
            .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(300))
        {
            return Ok(false);
        }
        self.changed_at = None;
        match snapshot.validate(&self.dir) {
            Ok(set) => {
                let privacy_required = stricter_privacy(&self.current, &set);
                self.privacy_held |= privacy_required;
                self.network_held |= set.config.general.offline
                    || privacy_required
                    || changed_auth(&self.current, &set);
                self.pending = Some(Pending {
                    set,
                    retry_at: now,
                    failures: 0,
                    privacy_required,
                });
                self.error = None;
                Ok(true)
            }
            Err(e) => {
                self.error = Some(e.to_string());
                Err(e)
            }
        }
    }
}
#[cfg(test)]
mod tests;
