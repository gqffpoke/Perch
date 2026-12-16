//! Conflict-aware write path. Never hand an editor the active live file.
use super::*;
use std::io::Write;
use tempfile::NamedTempFile;
use toml_edit::DocumentMut;

fn selected(dir: &Path, name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    ensure(
        FILENAMES.contains(&name)
            || (path.parent() == Some(Path::new("themes"))
                && path.extension().is_some_and(|x| x == "toml")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(paths::safe_component)),
        "expected config.toml, rules.toml, searches.toml, keymap.toml or themes/NAME.toml",
    )?;
    Ok(dir.join(path))
}

fn resolved(path: &Path) -> Result<PathBuf> {
    if path.try_exists()? {
        return Ok(path.canonicalize()?);
    }
    ensure(
        !path.is_symlink(),
        "refusing to replace a broken symbolic link",
    )?;
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("missing parent directory"))?;
    fs::create_dir_all(parent)?;
    Ok(parent.canonicalize()?.join(
        path.file_name()
            .ok_or_else(|| Error::invalid("missing file name"))?,
    ))
}
/// Optimistic edit session for one TOML file. Existing symlinks point to the
/// same location after the update; user-edited files are never force-replaced.
pub struct Edit {
    dir: PathBuf,
    path: PathBuf,
    dest: PathBuf,
    original: Option<String>,
}
impl Edit {
    /// Load a supported file, resolving its parent and any symlink. Creates
    /// the containing directory if it does not exist.
    ///
    /// # Errors
    /// Fails for disallowed names, broken symlinks or unreadable UTF-8.
    pub fn open(dir: &Path, name: &str) -> Result<Self> {
        let path = selected(dir, name)?;
        let dest = resolved(&path)?;
        let original = read_optional(&dest)?;
        Ok(Self {
            dir: dir.to_owned(),
            path,
            dest,
            original,
        })
    }
    /// Read a comment-preserving editable TOML document.
    ///
    /// # Errors
    /// Use an external editor to repair syntax errors.
    pub fn document(&self) -> Result<DocumentMut> {
        self.original
            .as_deref()
            .unwrap_or_default()
            .parse()
            .map_err(|_| Error::invalid("invalid TOML; repair syntax using an external editor"))
    }
    /// Validate and atomically persist a candidate. The editor session is consumed.
    ///
    /// # Errors
    /// Fails on validation, conflicts, or any failure preparing the replacement.
    pub fn save(self, candidate: &str) -> Result<()> {
        self.save_before_commit(candidate, || Ok(()))
    }
    // The callback is a fault-injection seam; production never blocks on
    // application I/O between staging and the final check.
    pub(super) fn save_before_commit(
        self,
        candidate: &str,
        before_commit: impl FnOnce() -> std::io::Result<()>,
    ) -> Result<()> {
        ensure(candidate.len() as u64 <= MAX_FILE, "file is too large")?;
        let overlay = Some((self.path.as_path(), candidate));
        let snapshot = Snapshot::capture(&self.dir, overlay)?;
        snapshot.validate(&self.dir)?;
        let parent = self
            .dest
            .parent()
            .ok_or_else(|| Error::invalid("invalid target path"))?;
        let mut prepared = NamedTempFile::new_in(parent)?;
        prepared.write_all(candidate.as_bytes())?;
        if self.original.is_some() {
            let permissions = fs::metadata(&self.dest)?.permissions();
            ensure(!permissions.readonly(), "configuration is read-only")?;
            prepared.as_file().set_permissions(permissions)?;
        }
        prepared.as_file().sync_all()?;
        before_commit()?;
        // Atomic replacement and optimistic conflict checks are distinct:
        // unrelated programs do not share Perch's lock, so check the entire
        // edited generation as late as possible, not just the editor's file.
        if Snapshot::capture(&self.dir, overlay)? != snapshot
            || resolved(&self.path)? != self.dest
            || read_optional(&self.dest)? != self.original
        {
            return Err(Error::Conflict);
        }
        if self.original.is_some() {
            prepared.persist(&self.dest).map_err(|e| e.error)?;
        } else {
            prepared
                .persist_noclobber(&self.dest)
                .map_err(|e| e.error)?;
        }
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    }
}

/// Run a blocking external editor on a private copy, then validate and save.
/// The editor must wait for the document to close and signal failures via Err.
///
/// # Errors
/// Reports editor failures, invalid candidates, stale input or I/O errors.
pub fn edit_with(
    dir: &Path,
    name: &str,
    run: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<()> {
    let session = Edit::open(dir, name)?;
    let draft = tempfile::Builder::new()
        .suffix(".toml")
        .tempfile_in(&session.dir)?
        .into_temp_path();
    // The suffix is .toml but drafts live outside the themes subdirectory,
    // so the watcher never validates a half-written draft.
    fs::write(&draft, session.original.as_deref().unwrap_or_default())?;
    run(&draft)?;
    ensure(
        !draft.is_symlink(),
        "the editor replaced its draft with a symlink",
    )?;
    let updated =
        read_optional(&draft)?.ok_or_else(|| Error::invalid("editor removed the file"))?;
    session.save(&updated)
}

/// Create a minimal configuration or a complete set of default files. Never
/// overwrite an existing file; preflight the whole requested set before writing.
///
/// # Errors
/// Returns an error if a file exists or creating the configuration fails.
pub fn init(dir: &Path, full: bool) -> Result<()> {
    let mut files = vec![(
        FILENAMES[0],
        if full {
            defaults()?
        } else {
            "schema_version = 1\n\n[refresh]\ninterval = \"15m\"\n".into()
        },
    )];
    if full {
        files.extend([
            (FILENAMES[1], "schema_version = 1\nrules = []\n".into()),
            (FILENAMES[2], "schema_version = 1\nsearches = []\n".into()),
            (
                FILENAMES[3],
                "# Customize key bindings per context.\n[articles]\n".into(),
            ),
        ]);
    }
    let mut sessions = Vec::new();
    for (name, contents) in files {
        let edit = Edit::open(dir, name)?;
        ensure(
            edit.original.is_none(),
            format!("{name} already exists; no files replaced"),
        )?;
        sessions.push((edit, contents));
    }
    for (edit, contents) in sessions {
        edit.save(&contents)?;
    }
    Ok(())
}
