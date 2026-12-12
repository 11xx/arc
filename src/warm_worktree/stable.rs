use super::*;
use std::io::Write;
use std::path::Component;

const OWNER: &str = "owner";
const LEASE: &str = "lease";
const INCOMPLETE: &str = "incomplete";

pub(super) fn lease_path(build: &Path) -> Result<PathBuf> {
    control_path(build, LEASE)
}

pub(super) fn incomplete_path(build: &Path) -> Result<PathBuf> {
    control_path(build, INCOMPLETE)
}

fn control_path(build: &Path, kind: &str) -> Result<PathBuf> {
    let parent = build
        .parent()
        .context("path-stable storage has no parent")?;
    Ok(parent.join(format!(".arc-worktree-{}.{kind}", source_path_key(build))))
}

struct Storage {
    build: PathBuf,
    cache: PathBuf,
    incomplete: PathBuf,
    guard: CommandLease,
}

pub(super) fn resolved_build_directory_for(
    path: &Path,
    storage_key: Option<&Path>,
    pinned: Option<PinnedCheckout<'_>>,
    hook: &Hook,
) -> Result<PathBuf> {
    let common = match pinned {
        Some(pin) => pin.common.to_path_buf(),
        None => fs::canonicalize(gitio::common_dir(path)?)?,
    };
    let build = if let Some(directory) = &hook.directory {
        let candidate = if directory.is_absolute() {
            directory.clone()
        } else {
            path.join(directory)
        };
        let resolved = resolve_directory(&candidate)?;
        if resolved.starts_with(path) && !resolved.starts_with(&common) {
            bail!("path-stable build directory must be outside the source checkout or inside Git common administrative storage");
        }
        crate::confinement::require_external(path, &resolved)?;
        resolved
    } else {
        let arc = private_directory(&common, "arc")?;
        let cache = private_directory(&arc, "cache")?;
        let stable = private_directory(&cache, "path-stable-worktrees")?;
        stable.join(source_path_key(storage_key.unwrap_or(path)))
    };
    if path.starts_with(&build) || common.starts_with(&build) {
        bail!("path-stable build storage must not contain the source checkout or Git common directory");
    }
    Ok(build)
}

impl Storage {
    fn open(path: &Path, hook: &Hook, timeout: u64) -> Result<Self> {
        Self::open_with_wait(path, None, None, hook, timeout, false)
    }

    fn open_with_wait(
        path: &Path,
        storage_key: Option<&Path>,
        pinned: Option<PinnedCheckout<'_>>,
        hook: &Hook,
        timeout: u64,
        wait: bool,
    ) -> Result<Self> {
        let common = match pinned {
            Some(pin) => pin.common.to_path_buf(),
            None => fs::canonicalize(gitio::common_dir(path)?)?,
        };
        let build = resolved_build_directory_for(path, storage_key, pinned, hook)?;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(
            build
                .parent()
                .context("path-stable storage has no parent")?,
        )?;
        let build_lease = control_path(&build, LEASE)?;
        let file = acquire_lease_with_mode(&build_lease, "path-stable build", wait)?;
        owned_marker(
            &control_path(&build, OWNER)?,
            &format!(
                "arc-worktree-path-stable/1\n{}\n{}\n",
                source_path_key(&common),
                source_path_key(&build)
            ),
        )?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&build)?;
        if !fs::symlink_metadata(&build)?.file_type().is_dir() || fs::canonicalize(&build)? != build
        {
            bail!("path-stable storage changed identity while opening");
        }
        let cache = owned_cache(&common, &cache_key(hook, timeout))?;
        Ok(Self {
            build: build.clone(),
            cache: cache.clone(),
            incomplete: control_path(&build, INCOMPLETE)?,
            guard: CommandLease {
                files: vec![file],
                build_lease: Some(build_lease),
                storage: Some(CommandStorage {
                    build: build.clone(),
                    cache,
                    owned_build: hook.directory.is_none(),
                }),
            },
        })
    }

    fn configure(&self, command: &mut Command, path: &Path, source: &Source) {
        command
            .envs(environment(
                path,
                &source.revision,
                &source.tree,
                &self.cache,
                &self.build,
            ))
            .env_remove("CARGO_TARGET_DIR")
            .env("GIT_OPTIONAL_LOCKS", "0");
        self.guard.inherit(command);
    }

    fn require_complete(&self) -> Result<()> {
        match fs::symlink_metadata(&self.incomplete) {
            Ok(_) => bail!("path-stable preparation is incomplete; run successful preparation before using its outputs"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("cannot inspect path-stable preparation state"),
        }
    }

    /// Run the preparation command, if one is declared, reporting whether
    /// it ran and succeeded.
    fn prepare(&mut self, path: &Path, source: &Source, hook: &Hook, timeout: u64) -> Result<bool> {
        self.prepare_with_wait(path, None, None, source, hook, timeout, false, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_with_wait(
        &mut self,
        path: &Path,
        pinned_source_fd: Option<std::os::fd::RawFd>,
        verify_ownership: Option<&dyn Fn() -> Result<()>>,
        source: &Source,
        hook: &Hook,
        timeout: u64,
        wait: bool,
        reserved: Option<File>,
    ) -> Result<bool> {
        let Some(command) = hook.command.as_deref() else {
            self.require_complete()?;
            return Ok(false);
        };
        let cache_lease = if let Some(file) = reserved {
            use std::os::unix::fs::MetadataExt;
            let held = file.metadata()?;
            let current = fs::symlink_metadata(self.cache.join("lease"))?;
            anyhow::ensure!(
                (held.dev(), held.ino()) == (current.dev(), current.ino()),
                "preparation cache changed during slot checkout"
            );
            file
        } else {
            lease_with_mode(&self.cache, wait)?
        };
        self.guard.files.push(cache_lease);
        let incomplete = &self.incomplete;
        let mut marker = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(incomplete)?;
        if !marker.metadata()?.is_file() {
            bail!("path-stable preparation state is not a regular file");
        }
        marker.write_all(b"arc-worktree-incomplete/1\n")?;
        marker.sync_all()?;
        let outcome = run_hook(
            path,
            pinned_source_fd,
            source,
            command,
            timeout,
            &self.cache,
            &self.build,
            &self.guard,
        );
        if let Err(error) = &outcome {
            if error.is::<crate::interruption::Interrupted>() {
                return Err(outcome.unwrap_err());
            }
        }
        let after = Source::observe_with_fd(path, pinned_source_fd)?;
        if after != *source {
            return Err(SourceMutation(source.changed_fields(&after)).into());
        }
        outcome.context("path-stable preparation failed; retained outputs are unavailable")?;
        // Verify checkout ownership before clearing the incomplete marker so
        // path-stable storage never commits outputs from a moved or replaced
        // checkout.
        if let Some(check) = verify_ownership {
            check()?;
        }
        fs::remove_file(incomplete)?;
        // The stable lease spans preparation and its caller; the cache is
        // protected only while the hook can write it.
        self.guard.files.pop();
        Ok(true)
    }
}

/// Resolve existing ancestors before checking source containment. Missing
/// components are literal directories and cannot redirect into the source.
fn resolve_directory(path: &Path) -> Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                match fs::symlink_metadata(&resolved) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        resolved = fs::canonicalize(&resolved)?;
                    }
                    Ok(metadata) if !metadata.is_dir() => bail!(
                        "path-stable build ancestor is not a directory: {}",
                        resolved.display()
                    ),
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).context("cannot resolve path-stable build storage")
                    }
                }
            }
            Component::Prefix(_) => unreachable!("Unix paths have no prefix"),
        }
    }
    Ok(resolved)
}

/// Prepare stable storage, reporting whether a preparation command ran and
/// succeeded.
pub(super) fn prepare(
    path: &Path,
    (hook, timeout): &(Hook, u64),
    reserved: Option<File>,
) -> Result<bool> {
    let source = Source::observe(path)?;
    let mut storage = Storage::open(path, hook, *timeout)?;
    let prepared =
        storage.prepare_with_wait(path, None, None, &source, hook, *timeout, false, reserved)?;
    eprintln!(
        "worktree preparation: path-stable storage {}",
        storage.build.display()
    );
    Ok(prepared)
}

pub(super) fn configure(
    command: &mut Command,
    path: &Path,
    (hook, timeout): &(Hook, u64),
    usage: Use,
) -> Result<CommandLease> {
    let source = Source::observe(path)?;
    let mut storage = Storage::open(path, hook, *timeout)?;
    match usage {
        Use::Gate => {
            if storage.prepare(path, &source, hook, *timeout)? {
                crate::slots::record_built(path)?;
            }
        }
        Use::Probe => storage.require_complete()?,
        Use::Invalidate => {}
    }
    storage.configure(command, path, &source);
    Ok(storage.guard)
}

/// Prepare path-stable storage and retain its exclusive build lease through
/// subsequent probing and gate execution.
pub(super) fn prepare_and_hold(
    path: &Path,
    storage_key: Option<&Path>,
    pinned: Option<PinnedCheckout<'_>>,
    owned_source_fd: Option<std::os::fd::OwnedFd>,
    verify_ownership: Option<&dyn Fn() -> Result<()>>,
    (hook, timeout): &(Hook, u64),
) -> Result<PreparedStorage> {
    let source_fd = owned_source_fd.as_ref().map(AsRawFd::as_raw_fd);
    let source = Source::observe_with_fd(path, source_fd)?;
    let mut storage = Storage::open_with_wait(path, storage_key, pinned, hook, *timeout, true)?;
    if storage.prepare_with_wait(
        path,
        source_fd,
        verify_ownership,
        &source,
        hook,
        *timeout,
        true,
        None,
    )? && pinned.is_none()
    {
        crate::slots::record_built(path)?;
    }
    eprintln!(
        "worktree preparation: path-stable storage {}",
        storage.build.display()
    );
    Ok(PreparedStorage::from_parts(
        path.to_path_buf(),
        source.revision,
        source.tree,
        storage.cache,
        storage.build,
        storage.guard,
        owned_source_fd,
    ))
}
