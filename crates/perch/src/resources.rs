//! Local resource policy. Never evict the database, backups or unrecognized cache files.
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const MIB: u64 = 1024 * 1024;
const SOFT: u64 = 512 * MIB;
const LARGE: u64 = 128 * MIB;
const FETCH: u64 = 64 * MIB;
const WRITE: u64 = 16 * MIB;
const IMAGE_CAP: u64 = 10 * MIB;
const CACHE_MARKER: &str = "Perch generated image cache v1\n";
const MAX_STATE: u64 = 32 * 1024;
const CACHE_NAMESPACE: &str = "perch-images-v1";

#[derive(Copy, Clone, Debug, Default, Serialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum Pressure {
    #[default]
    Healthy,
    TrimCache,
    BlockLarge,
    Offline,
    ReadOnly,
}

#[derive(Copy, Clone, Debug)]
pub enum Work {
    Small,
    Large,
    Fetch,
}

impl Pressure {
    pub fn from_free(bytes: u64) -> Self {
        match bytes {
            n if n < WRITE => Self::ReadOnly,
            n if n < FETCH => Self::Offline,
            n if n < LARGE => Self::BlockLarge,
            n if n < SOFT => Self::TrimCache,
            _ => Self::Healthy,
        }
    }
    pub fn allows(self, work: Work) -> bool {
        match work {
            Work::Small => self < Self::ReadOnly,
            Work::Large => self < Self::BlockLarge,
            Work::Fetch => self < Self::Offline,
        }
    }
    pub fn message(self) -> &'static str {
        match self {
            Self::Healthy => "Disk space is available.",
            Self::TrimCache => "Disk space is low. Perch is discarding its generated image cache.",
            Self::BlockLarge => "Disk space is low. Large writes and backups are paused.",
            Self::Offline => "Disk space is low. Feed updates and large writes are paused.",
            Self::ReadOnly => {
                "Perch is read-only after a storage error or low disk space. Free space outside Perch, check the profile, and run database resume or reopen the reader."
            }
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Serialize)]
pub struct Health {
    pub phase: Pressure,
    pub available_bytes: Option<u64>,
    pub write_failed: bool,
}

#[derive(Default)]
pub struct Resources {
    health: Mutex<Health>,
    cache: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Resources {
    pub fn health(&self) -> Health {
        *lock(&self.health)
    }
    pub fn observe(&self, data: &Path, cache: &Path) -> bool {
        let available = data
            .ancestors()
            .find(|path| path.is_dir())
            .and_then(|path| perch_platform::available_space(path).ok());
        let changed = self.update_observation(available);
        if self.health().phase >= Pressure::TrimCache {
            let _ = self.trim_cache(cache, 0, None);
        }
        changed
    }
    fn update_observation(&self, available: Option<u64>) -> bool {
        let mut state = lock(&self.health);
        let old = state.phase;
        let phase = available.map_or(old, Pressure::from_free);
        state.available_bytes = available;
        state.phase = if state.write_failed {
            Pressure::ReadOnly
        } else {
            phase
        };
        state.phase != old
    }
    /// SQLite FULL may indicate a file quota rather than the volume. Even if
    /// the next volume probe looks healthy, require an explicit checked resume.
    pub fn failed_write(&self, cache: &Path) {
        {
            let mut state = lock(&self.health);
            state.write_failed = true;
            state.phase = Pressure::ReadOnly;
        }
        let _ = self.trim_cache(cache, 0, None);
    }
    pub fn resume(&self) -> bool {
        let mut state = lock(&self.health);
        let Some(available) = state.available_bytes else {
            return false;
        };
        if available < SOFT {
            return false;
        }
        state.write_failed = false;
        state.phase = Pressure::Healthy;
        true
    }
    pub fn read_image(&self, root: &Path, url: &str) -> io::Result<Option<Vec<u8>>> {
        let _guard = lock(&self.cache);
        let Some(dir) = namespace(root, false)? else {
            return Ok(None);
        };
        let path = dir.join(cache_key(url));
        if !path.is_file() {
            return Ok(None);
        }
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.file_type().is_file() || metadata.len() > IMAGE_CAP {
            return Ok(None);
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        fs::File::open(path)?
            .take(IMAGE_CAP + 1)
            .read_to_end(&mut bytes)?;
        Ok((bytes.len() as u64 <= IMAGE_CAP).then_some(bytes))
    }
    pub fn write_image(&self, root: &Path, url: &str, bytes: &[u8], limit: u64) -> io::Result<()> {
        if limit == 0
            || bytes.len() as u64 > IMAGE_CAP.min(limit)
            || self.health().phase != Pressure::Healthy
        {
            return Ok(());
        }
        let _guard = lock(&self.cache);
        let Some(dir) = namespace(root, true)? else {
            return Ok(());
        };
        let path = dir.join(cache_key(url));
        if !path.try_exists()? {
            let mut file = tempfile::NamedTempFile::new_in(&dir)?;
            file.write_all(bytes)?;
            match file.persist_noclobber(path) {
                Ok(_) => {}
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.error),
            }
        }
        trim(&dir, limit, None)
    }
    pub fn trim_cache(&self, root: &Path, limit: u64, age: Option<Duration>) -> io::Result<()> {
        let _guard = lock(&self.cache);
        if let Some(dir) = namespace(root, false)? {
            trim(&dir, limit, age)?;
        }
        Ok(())
    }
}

fn cache_key(url: &str) -> String {
    format!("{}.img", blake3::hash(url.as_bytes()).to_hex())
}

fn namespace(root: &Path, create: bool) -> io::Result<Option<PathBuf>> {
    let dir = root.join(CACHE_NAMESPACE);
    if !dir.try_exists()? {
        if !create {
            return Ok(None);
        }
        fs::create_dir_all(root)?;
        if fs::create_dir(&dir).is_ok() {
            let mut marker = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.join(".managed"))?;
            marker.write_all(CACHE_MARKER.as_bytes())?;
        }
    }
    let canonical = dir.canonicalize()?;
    let root = root.canonicalize()?;
    if canonical.parent() != Some(root.as_path())
        || canonical.file_name() != Some(CACHE_NAMESPACE.as_ref())
    {
        return Ok(None);
    }
    let marker = canonical.join(".managed");
    if !fs::symlink_metadata(&marker)
        .is_ok_and(|m| m.file_type().is_file() && m.len() == CACHE_MARKER.len() as u64)
        || fs::read_to_string(&marker)? != CACHE_MARKER
    {
        return Ok(None);
    }
    Ok(Some(canonical))
}

fn trim(dir: &Path, limit: u64, age: Option<Duration>) -> io::Result<()> {
    let mut items = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let label = entry.file_name();
        let valid = label
            .to_str()
            .and_then(|name| name.strip_suffix(".img"))
            .is_some_and(|hash| {
                hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
        if !valid || !entry.file_type()?.is_file() {
            continue;
        }
        let metadata = entry.metadata()?;
        items.push((
            metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            metadata.len(),
            entry.path(),
        ));
    }
    items.sort_by_key(|x| std::cmp::Reverse(x.0));
    let mut used = 0u64;
    for (modified, len, path) in items {
        let old = age.is_some_and(|age| modified.elapsed().is_ok_and(|elapsed| elapsed >= age));
        if old || used.saturating_add(len) > limit {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        } else {
            used = used.saturating_add(len);
        }
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ViewState {
    version: u8,
    focus: Option<String>,
    mode: Option<String>,
    sidebar: Option<bool>,
    preview: Option<bool>,
    status: Option<bool>,
    guide: Option<bool>,
    hide_empty: Option<bool>,
    density: Option<u8>,
    side: Option<u16>,
    right: Option<u16>,
    bottom: Option<u16>,
    fixed_side: Option<u16>,
    fixed_right: Option<u16>,
    sort: Option<String>,
    descending: Option<bool>,
    scope: Option<u8>,
    feed: Option<i64>,
    offset: Option<usize>,
    article_id: Option<i64>,
}

fn validate_state(state: &ViewState) -> bool {
    let safe = |s: &String| {
        s.len() <= 40
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b' '))
    };
    state.version == 1
        && [&state.focus, &state.mode, &state.sort]
            .iter()
            .all(|value| value.as_ref().is_none_or(safe))
        && state.scope.is_none_or(|scope| scope <= 15)
        && state.feed.is_none_or(|x| x > 0)
        && state.article_id.is_none_or(|x| x > 0)
}

pub fn read_state(dir: &Path) -> Option<Value> {
    let path = dir.join("view-v1.json");
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_STATE {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_STATE + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_STATE {
        return None;
    }
    let state: ViewState = serde_json::from_slice(&bytes).ok()?;
    validate_state(&state)
        .then_some(())
        .and_then(|_| serde_json::to_value(state).ok())
}

pub fn write_state(dir: &Path, input: &str) -> io::Result<()> {
    if input.len() as u64 > MAX_STATE {
        return Err(io::Error::other("UI state is too large."));
    }
    let state: ViewState =
        serde_json::from_str(input).map_err(|_| io::Error::other("Invalid UI state."))?;
    if !validate_state(&state) {
        return Err(io::Error::other("Invalid UI state."));
    }
    fs::create_dir_all(dir)?;
    let dest = dir.join("view-v1.json");
    if fs::symlink_metadata(&dest).is_ok_and(|m| !m.file_type().is_file()) {
        return Err(io::Error::other(
            "Refusing to replace a linked UI state file.",
        ));
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let mut normalized = serde_json::to_value(&state).map_err(io::Error::other)?;
    if let Some(map) = normalized.as_object_mut() {
        map.retain(|_, value| !value.is_null());
    }
    serde_json::to_writer(file.as_file_mut(), &normalized).map_err(io::Error::other)?;
    file.as_file().sync_all()?;
    file.persist(dest).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradual_pressure_gates_operations_and_explicit_resume() {
        let live = Resources::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        live.update_observation(Some(384 * MIB));
        assert_eq!(live.health().phase, Pressure::TrimCache);
        assert!(live.health().phase.allows(Work::Large));
        live.update_observation(Some(96 * MIB));
        assert!(!live.health().phase.allows(Work::Large));
        assert!(live.health().phase.allows(Work::Fetch));
        live.update_observation(Some(48 * MIB));
        assert!(!live.health().phase.allows(Work::Fetch));
        assert!(live.health().phase.allows(Work::Small));
        live.update_observation(Some(1));
        assert!(!live.health().phase.allows(Work::Small));
        live.update_observation(Some(1024 * MIB));
        assert_eq!(live.health().phase, Pressure::Healthy);
        live.failed_write(path);
        live.update_observation(Some(2 * 1024 * MIB));
        assert_eq!(live.health().phase, Pressure::ReadOnly);
        assert!(live.resume());
    }

    #[test]
    fn cache_pressure_removes_only_owned_image_files() {
        let live = Resources::default();
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("keep"), b"user file").unwrap();
        live.write_image(dir.path(), "https://example.test/a", b"contents", 100)
            .unwrap();
        assert_eq!(
            live.read_image(dir.path(), "https://example.test/a")
                .unwrap(),
            Some(b"contents".to_vec())
        );
        fs::write(
            dir.path().join(CACHE_NAMESPACE).join("unknown"),
            b"user file",
        )
        .unwrap();
        live.trim_cache(dir.path(), 0, None).unwrap();
        assert!(
            live.read_image(dir.path(), "https://example.test/a")
                .unwrap()
                .is_none()
        );
        assert!(dir.path().join("keep").is_file());
        assert!(dir.path().join(CACHE_NAMESPACE).join("unknown").is_file());
    }

    #[test]
    fn profile_state_isolated_and_unknown_or_corrupt_values_are_ignored() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        assert!(read_state(a.path()).is_none());
        write_state(
            a.path(),
            r#"{"version":1,"sort":"fetched","scope":0,"feed":2,"offset":200}"#,
        )
        .unwrap();
        assert_eq!(read_state(a.path()).unwrap()["feed"], 2);
        assert_eq!(read_state(a.path()).unwrap()["scope"], 0);
        assert!(
            !fs::read_to_string(a.path().join("view-v1.json"))
                .unwrap()
                .contains(":null")
        );
        assert!(read_state(b.path()).is_none());
        assert!(write_state(a.path(), r#"{"version":1,"query":"private"}"#).is_err());
        assert_eq!(read_state(a.path()).unwrap()["offset"], 200);
        fs::write(a.path().join("view-v1.json"), b"damaged").unwrap();
        assert!(read_state(a.path()).is_none());
    }
}
