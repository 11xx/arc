use super::*;

pub(super) fn exclusive_root() -> Result<PathBuf> {
    // Lock names share one account namespace even when projects relocate their ledgers.
    let home = crate::config::sandbox()?.unwrap_or(crate::config::real_home()?);
    Ok(crate::config::ai_home_under(&home).join("arc/exclusive"))
}

pub(crate) fn lock_key(name: &str) -> String {
    hex::encode(Sha256::digest(name.as_bytes()))
}

pub(super) fn lock_path_for(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{key}.lock"))
}

pub(super) fn state_dir_for(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{key}.d"))
}

pub(super) fn receipts_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("receipts")
}

pub(super) fn waiters_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("waiters")
}

pub(super) fn cancels_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("cancels")
}

pub(super) fn meta_lock_path(state_dir: &Path) -> PathBuf {
    state_dir.join("meta.lock")
}

pub(super) fn seq_path(state_dir: &Path) -> PathBuf {
    state_dir.join("seq")
}

pub(super) fn name_path(state_dir: &Path) -> PathBuf {
    state_dir.join("name")
}

pub(super) fn wake_path(state_dir: &Path) -> PathBuf {
    state_dir.join("wake")
}

pub(super) fn fairness_path(state_dir: &Path) -> PathBuf {
    state_dir.join("fairness.json")
}

pub(super) fn waiter_lock_path(state_dir: &Path, request_id: &str) -> PathBuf {
    waiters_dir(state_dir).join(format!("{request_id}.lock"))
}

pub(super) fn cancel_marker_path(state_dir: &Path, request_id: &str) -> PathBuf {
    cancels_dir(state_dir).join(format!("{request_id}.cancel"))
}

pub(super) fn receipt_path(state_dir: &Path, request_id: &str) -> PathBuf {
    receipts_dir(state_dir).join(format!("{request_id}.json"))
}

pub(super) fn ensure_safe_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            anyhow::ensure!(
                !meta.file_type().is_symlink() && meta.is_dir(),
                "exclusive state directory {} must be a real directory",
                path.display()
            );
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(path) {
                Ok(()) => Ok(()),
                Err(create_err) if create_err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = fs::symlink_metadata(path)?;
                    anyhow::ensure!(
                        !meta.file_type().is_symlink() && meta.is_dir(),
                        "exclusive state directory {} must be a real directory",
                        path.display()
                    );
                    Ok(())
                }
                Err(create_err) => Err(create_err.into()),
            }
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) fn ensure_state_layout(
    root: &Path,
    key: &str,
    name: &str,
) -> Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(root)?;
    ensure_safe_dir(root)?;
    let state_dir = state_dir_for(root, key);
    ensure_safe_dir(&state_dir)?;
    ensure_safe_dir(&receipts_dir(&state_dir))?;
    ensure_safe_dir(&waiters_dir(&state_dir))?;
    ensure_safe_dir(&cancels_dir(&state_dir))?;
    let name_file = name_path(&state_dir);
    if !name_file.exists() {
        let _ = write_atomic_file(&name_file, name.as_bytes());
    }
    Ok((lock_path_for(root, key), state_dir))
}

pub(super) fn open_regular_rw(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "exclusive file {} is not a regular file",
        path.display()
    );
    Ok(file)
}

pub(super) fn open_existing_regular_ro(path: &Path) -> std::io::Result<Option<File>> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => {
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "exclusive file is not a regular file",
                ));
            }
            Ok(Some(file))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("exclusive atomic write path has no parent")?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("exclusive atomic write path has invalid file name")?;
    let tmp = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        ulid::Ulid::new()
    ));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(super) fn touch_wake(state_dir: &Path) {
    let path = wake_path(state_dir);
    if let Ok(mut file) = open_regular_rw(&path) {
        let _ = file.seek(SeekFrom::Start(0));
        let _ = file.write_all(b"1");
        let _ = file.flush();
    }
}

pub(super) fn release_flock(file: Option<File>) {
    if let Some(file) = file {
        // Explicitly unlock the open file description before closing so a
        // concurrent thread between fork() and exec() cannot keep the flock
        // held until exec closes O_CLOEXEC descriptors.
        let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        drop(file);
    }
}
