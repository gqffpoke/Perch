//! Pure resolution of profile paths. Do not create anything during resolution.
use super::{Error, Result, ensure};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};
/// Explicit global options. CLI values take precedence over the environment.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Named independent profile; the default profile uses no suffix.
    pub profile: Option<String>,
    /// Configuration base directory.
    pub config_dir: Option<PathBuf>,
    /// Data base directory.
    pub data_dir: Option<PathBuf>,
    /// Use the directory beside this executable for all storage.
    pub portable: bool,
}
/// Locations scoped to one profile.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Paths {
    /// Selected profile.
    pub profile: String,
    /// TOML files.
    pub config: PathBuf,
    /// Persistent data.
    pub data: PathBuf,
    /// SQLite file.
    pub db: PathBuf,
    /// Disposable cache.
    pub cache: PathBuf,
    /// Session state.
    pub state: PathBuf,
    /// Local logs.
    pub logs: PathBuf,
    /// Backups.
    pub backups: PathBuf,
}

pub(super) fn safe_component(label: &str) -> bool {
    let reserved = label
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !label.is_empty()
        && label.len() <= 128
        && !label.ends_with([' ', '.'])
        && !label.starts_with('.')
        && label.trim() == label
        && !label
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        && !matches!(
            reserved.as_str(),
            "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
        )
        && !matches!(reserved.get(0..3), Some("COM" | "LPT"))
            .then(|| reserved.get(3..))
            .flatten()
            .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
}
impl Paths {
    /// Resolve global options, PERCH_* overrides and XDG defaults without writes.
    ///
    /// # Errors
    /// Rejects unsafe profile names and ambiguous portable paths.
    pub fn resolve(options: &Options) -> Result<Self> {
        Self::build(
            options,
            |k| env::var_os(k).filter(|v| !v.is_empty()),
            &env::current_exe()?,
        )
    }

    fn build(opts: &Options, get: impl Fn(&str) -> Option<OsString>, exe: &Path) -> Result<Self> {
        let profile = opts
            .profile
            .clone()
            .or_else(|| get("PERCH_PROFILE").and_then(|x| x.into_string().ok()))
            .unwrap_or_else(|| "default".into());
        ensure(safe_component(&profile), "invalid profile name")?;
        let env_path = |k: &str| get(k).map(PathBuf::from);
        let portable = exe
            .parent()
            .ok_or_else(|| Error::invalid("executable has no parent directory"))?
            .join("perch-portable");
        let home = || {
            env_path(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .ok_or_else(|| Error::invalid("home directory not found"))
        };
        let xdg = |k: &str, suffix: &str| -> Result<PathBuf> {
            if let Some(p) = env_path(k).filter(|p| p.is_absolute()) {
                Ok(p.join("perch"))
            } else {
                Ok(home()?.join(suffix).join("perch"))
            }
        };
        let config = opts
            .config_dir
            .clone()
            .or_else(|| env_path("PERCH_CONFIG_DIR"));
        let data = opts.data_dir.clone().or_else(|| env_path("PERCH_DATA_DIR"));
        let state = env_path("PERCH_STATE_DIR");
        let cache = env_path("PERCH_CACHE_DIR");
        let (config, data, state, cache, logs, backups) = if opts.portable {
            ensure(
                config.is_none() && data.is_none() && state.is_none() && cache.is_none(),
                "--portable cannot be combined with directory overrides",
            )?;
            (
                portable.join("config"),
                portable.join("data"),
                portable.join("state"),
                portable.join("cache"),
                portable.join("logs"),
                portable.join("backups"),
            )
        } else {
            let config = match config {
                Some(d) => d,
                None => xdg("XDG_CONFIG_HOME", ".config")?,
            };
            let data_override = data.is_some();
            let state_override = state.is_some();
            let win = || {
                env_path("LOCALAPPDATA")
                    .map(|p| p.join("perch"))
                    .ok_or_else(|| Error::invalid("LOCALAPPDATA is missing"))
            };
            let data = match data {
                Some(p) => p,
                None if cfg!(windows) => win()?.join("data"),
                None => xdg("XDG_DATA_HOME", ".local/share")?,
            };
            // A private data root must not spill auxiliary files into the normal profile.
            let state = match state {
                Some(p) => p,
                None if data_override => data.join("state"),
                None if cfg!(windows) => win()?.join("state"),
                None => xdg("XDG_STATE_HOME", ".local/state")?,
            };
            let cache = match cache {
                Some(p) => p,
                None if data_override => data.join("cache"),
                None if cfg!(windows) => win()?.join("cache"),
                None => xdg("XDG_CACHE_HOME", ".cache")?,
            };
            let logs = if cfg!(windows) && !state_override && !data_override {
                win()?.join("logs")
            } else {
                state.join("logs")
            };
            let backups = if cfg!(windows) && !data_override {
                win()?.join("backups")
            } else {
                data.join("backups")
            };
            (config, data, state, cache, logs, backups)
        };
        let scoped = |p: PathBuf| -> Result<PathBuf> {
            ensure(!p.as_os_str().is_empty(), "empty directory override")?;
            let p = std::path::absolute(p)?;
            Ok(if profile == "default" {
                p
            } else {
                p.join("profiles").join(&profile)
            })
        };
        let data = scoped(data)?;
        Ok(Self {
            db: data.join("perch.db"),
            config: scoped(config)?,
            data,
            cache: scoped(cache)?,
            state: scoped(state)?,
            logs: scoped(logs)?,
            backups: scoped(backups)?,
            profile,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_profile_traversal_and_reserved_names() {
        for label in [
            ".",
            "..",
            " bad",
            "a.",
            "a\\b",
            "COM1",
            "CON.txt",
            "NUL",
            "x:y",
            "..//escape",
            "a*",
            "a\n",
            "LPT²",
        ] {
            assert!(!safe_component(label), "{label}");
        }
        for label in ["研修", "main", "profile-123", "tools.v1"] {
            assert!(safe_component(label));
        }
    }
    #[test]
    fn precedence_and_portability() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let env = |k: &str| match k {
            "PERCH_CONFIG_DIR" | "PERCH_DATA_DIR" => Some(dir.join("env").into_os_string()),
            "PERCH_PROFILE" => Some("other".into()),
            _ => None,
        };
        let exe = dir.join("binary");
        let mut options = Options {
            profile: Some("test".into()),
            config_dir: Some(dir.join("cli")),
            ..Options::default()
        };
        let got = Paths::build(&options, env, &exe).unwrap();
        assert_eq!(got.config, dir.join("cli/profiles/test"));
        assert_eq!(got.db, dir.join("env/profiles/test/perch.db"));
        assert!(got.logs.starts_with(dir));
        options.portable = true;
        assert!(Paths::build(&options, env, &exe).is_err());
        let got = Paths::build(
            &Options {
                portable: true,
                ..Options::default()
            },
            |_| None,
            &exe,
        )
        .unwrap();
        assert_eq!(got.db, dir.join("perch-portable/data/perch.db"));
        assert!(!got.data.exists());
    }
}
