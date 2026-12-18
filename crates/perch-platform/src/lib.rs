//! OS integrations and same-user, profile-local coordination.
//!
//! Credential APIs never copy secrets into settings. The environment and file
//! backends are explicit, read-only references, not fallback stores.
mod desktop;
pub mod ipc;

pub use desktop::{copy, notify, notify_with_click, open_url, open_with};
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{self, ErrorKind, Read},
    path::Path,
};

/// Exclusive ownership of a profile. Closing the file releases the OS lock,
/// including after a process crash. The lock file itself is not deleted.
pub struct ProfileLock {
    _file: File,
}

impl ProfileLock {
    /// Report an existing profile owner without creating a directory or
    /// changing the contents of its lock file. An unowned lock may be briefly
    /// probed but is released before returning.
    ///
    /// # Errors
    /// An inaccessible or untestable lock is reported, not treated as unowned.
    pub fn is_owned(data_dir: &Path) -> io::Result<bool> {
        let file = match File::open(data_dir.join("perch.lock")) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Create the data directory if needed, then try to become its sole writer.
    /// Returns `Ok(None)` if another process owns the profile.
    ///
    /// # Errors
    /// Returns file access and locking failures. They must not be treated as
    /// permission to start a second writer.
    pub fn try_acquire(data_dir: &Path) -> io::Result<Option<Self>> {
        std::fs::create_dir_all(data_dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(data_dir.join("perch.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }
}

/// Bytes available to the current user on the filesystem containing this directory.
/// Does not create files or reserve space. The result is a momentary estimate.
///
/// # Errors
/// Returns an error for a missing directory, inaccessible filesystem, or path
/// that cannot be represented by the platform API.
pub fn available_space(path: &Path) -> io::Result<u64> {
    if !path.metadata()?.is_dir() {
        return Err(ErrorKind::NotADirectory.into());
    }
    #[cfg(windows)]
    {
        // An extended-length UNC directory requires the trailing separator.
        let canonical = path.canonicalize()?;
        let mut dir = canonical
            .to_str()
            .ok_or(ErrorKind::InvalidInput)?
            .to_owned();
        if !dir.ends_with('\\') {
            dir.push('\\');
        }
        let mut available = 0;
        winsafe::GetDiskFreeSpaceEx(Some(&dir), Some(&mut available), None, None)
            .map_err(io::Error::other)?;
        Ok(available)
    }
    #[cfg(unix)]
    {
        let stats = rustix::fs::statvfs(path)?;
        Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
    }
}

fn invalid_reference() -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, "invalid credential reference")
}

fn secret_error() -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, "credential unavailable")
}

#[cfg(all(feature = "system-keyring", windows))]
use keyring::Entry;
#[cfg(all(feature = "system-keyring", unix))]
use keyring_core::Entry;

#[cfg(feature = "system-keyring")]
fn key(id: &str) -> io::Result<Entry> {
    if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return Err(invalid_reference());
    }
    #[cfg(windows)]
    let entry = Entry::new("Perch", id);
    // The v4 convenience API caches even failed initialization. A desktop
    // Secret Service may start or restart after the first request.
    #[cfg(unix)]
    let entry = zbus_secret_service_keyring_store::Store::new().and_then(|store| {
        let store: std::sync::Arc<keyring_core::CredentialStore> = store;
        Entry::new_in_store(&store, "Perch", id)
    });
    entry.map_err(|_| secret_error())
}

/// Resolve a secret from `keyring:ID`, `env:NAME` or an explicitly configured
/// `file:PATH` (for example a secret-manager mount). Never runs a command.
///
/// # Errors
/// Bad references, unavailable backends, missing or empty secrets fail closed.
pub fn read_secret(reference: &str) -> io::Result<String> {
    let (scheme, key_id) = reference.split_once(':').ok_or_else(invalid_reference)?;
    if key_id.is_empty() || key_id.chars().any(char::is_control) {
        return Err(invalid_reference());
    }
    let value = match scheme {
        "env" if !key_id.contains('=') => std::env::var(key_id).map_err(|_| secret_error())?,
        "file" => {
            let f = File::open(key_id).map_err(|_| secret_error())?;
            if !f.metadata().map_err(|_| secret_error())?.is_file() {
                return Err(secret_error());
            }
            let mut value = String::new();
            f.take(65537)
                .read_to_string(&mut value)
                .map_err(|_| secret_error())?;
            if value.len() > 65536 {
                return Err(secret_error());
            }
            value.truncate(value.trim_end_matches(['\r', '\n']).len());
            value
        }
        #[cfg(feature = "system-keyring")]
        "keyring" => key(key_id)?.get_password().map_err(|_| secret_error())?,
        #[cfg(not(feature = "system-keyring"))]
        "keyring" => return Err(ErrorKind::Unsupported.into()),
        _ => return Err(invalid_reference()),
    };
    if value.is_empty() {
        return Err(secret_error());
    }
    Ok(value)
}

/// Save a secret only to the requested `keyring:ID`; never write plaintext.
///
/// # Errors
/// Returns an error when the keyring is unavailable, disabled or read-only.
pub fn save_secret(reference: &str, value: &str) -> io::Result<()> {
    if value.is_empty() {
        return Err(invalid_reference());
    }
    let Some(id) = reference.strip_prefix("keyring:") else {
        return Err(invalid_reference());
    };
    #[cfg(feature = "system-keyring")]
    {
        key(id)?.set_password(value).map_err(|_| secret_error())
    }
    #[cfg(not(feature = "system-keyring"))]
    {
        let _ = id;
        Err(ErrorKind::Unsupported.into())
    }
}
