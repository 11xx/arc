//! Project-owned build preparation with isolated or persistent output directories.

use crate::perf::Counted;
use crate::project_command::Command;
use crate::{gitio, process_group};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

mod stable;

const CONFIG: &str = ".arc/worktrees.toml";

#[derive(Debug)]
pub(crate) struct SourceMutation(String);

impl std::fmt::Display for SourceMutation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "worktree preparation changed source, index, HEAD or untracked source paths; keeping checkout for inspection")?;
        if !self.0.is_empty() {
            write!(formatter, ": {}", self.0)?;
        }
        Ok(())
    }
}

impl std::error::Error for SourceMutation {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    prepare: Option<Hook>,
    slots: Option<crate::slots::Declaration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hook {
    command: Option<String>,
    timeout: Option<String>,
    #[serde(default)]
    mode: Mode,
    directory: Option<PathBuf>,
}

#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    #[default]
    SourceBound,
    PathStable,
}

#[derive(Clone)]
pub(crate) struct CommandStorage {
    build: PathBuf,
    cache: PathBuf,
    owned_build: bool,
}
impl CommandStorage {
    pub(crate) fn owned(&self) -> Vec<PathBuf> {
        std::iter::once(self.cache.clone())
            .chain(self.owned_build.then(|| self.build.clone()))
            .collect()
    }
    pub(crate) fn external(&self) -> Option<&Path> {
        (!self.owned_build).then_some(self.build.as_path())
    }
}

/// Keeps a configured command's mutable build storage exclusively leased.
#[derive(Default)]
pub struct CommandLease {
    files: Vec<File>,
    build_lease: Option<PathBuf>,
    storage: Option<CommandStorage>,
}

impl CommandLease {
    fn inherit(&self, command: &mut Command) {
        if let Some(storage) = &self.storage {
            command.storage(storage.clone());
        }
        if let Some(path) = &self.build_lease {
            command.env("ARC_WORKTREE_BUILD_LEASE", path).env(
                "ARC_WORKTREE_BUILD_LEASE_FD",
                self.files[0].as_raw_fd().to_string(),
            );
        }
        let descriptors: Vec<_> = self.files.iter().map(AsRawFd::as_raw_fd).collect();
        // SAFETY: fcntl is async-signal-safe. Only the owned child clears
        // CLOEXEC; every parent descriptor remains closed across unrelated execs.
        unsafe {
            command.pre_exec(move || {
                for descriptor in &descriptors {
                    let flags = libc::fcntl(*descriptor, libc::F_GETFD);
                    if flags < 0
                        || libc::fcntl(*descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
}

#[derive(PartialEq, Eq)]
struct Source {
    revision: String,
    tree: String,
    tracked: Vec<u8>,
    staged: Vec<u8>,
    untracked: Vec<u8>,
    index: Vec<u8>,
}

impl Source {
    fn changed_fields(&self, other: &Self) -> String {
        [
            ("revision", self.revision != other.revision),
            ("tree", self.tree != other.tree),
            ("tracked source", self.tracked != other.tracked),
            ("staged source", self.staged != other.staged),
            ("untracked paths", self.untracked != other.untracked),
            ("index", self.index != other.index),
        ]
        .into_iter()
        .filter_map(|(name, changed)| changed.then_some(name))
        .collect::<Vec<_>>()
        .join(", ")
    }
    fn observe(path: &Path) -> Result<Self> {
        Self::observe_with_fd(path, None)
    }

    fn observe_with_fd(path: &Path, pinned_cwd: Option<std::os::fd::RawFd>) -> Result<Self> {
        let revision = if pinned_cwd.is_some() {
            String::from_utf8(source_bytes_with_fd(
                path,
                pinned_cwd,
                &["rev-parse", "HEAD"],
            )?)
            .context("git rev-parse HEAD returned non-UTF-8")?
            .trim()
            .to_owned()
        } else {
            gitio::fresh_read(|| gitio::head(path))?
        };
        let tree = if pinned_cwd.is_some() {
            String::from_utf8(source_bytes_with_fd(
                path,
                pinned_cwd,
                &["rev-parse", "HEAD^{tree}"],
            )?)
            .context("git rev-parse HEAD^{tree} returned non-UTF-8")?
            .trim()
            .to_owned()
        } else {
            gitio::git(path, &["rev-parse", "HEAD^{tree}"])?
        };
        Ok(Self {
            revision,
            tree,
            tracked: source_bytes_with_fd(path, pinned_cwd, &["diff", "--binary", "HEAD", "--"])?,
            staged: source_bytes_with_fd(
                path,
                pinned_cwd,
                &["diff", "--cached", "--binary", "HEAD", "--"],
            )?,
            untracked: if is_tracked_only_source(path, pinned_cwd) {
                Vec::new()
            } else {
                source_bytes_with_fd(
                    path,
                    pinned_cwd,
                    &["ls-files", "--others", "--exclude-standard", "-z"],
                )?
            },
            index: index_entries_with_fd(path, pinned_cwd)?,
        })
    }

    fn fingerprint(&self) -> String {
        let mut digest = Sha256::new();
        for bytes in [
            self.revision.as_bytes(),
            self.tree.as_bytes(),
            &self.tracked,
            &self.staged,
            &self.untracked,
            &self.index,
        ] {
            digest.update((bytes.len() as u64).to_le_bytes());
            digest.update(bytes);
        }
        hex::encode(digest.finalize())
    }
}

fn is_tracked_only_source(path: &Path, pinned_cwd: Option<std::os::fd::RawFd>) -> bool {
    if pinned_cwd.is_none() {
        return gitio::tracked_only_worktree(path);
    }
    source_bytes_with_fd(
        path,
        pinned_cwd,
        &["config", "--get", "status.showUntrackedFiles"],
    )
    .ok()
    .and_then(|bytes| String::from_utf8(bytes).ok())
    .is_some_and(|value| value.trim().eq_ignore_ascii_case("no"))
}

fn index_entries_with_fd(path: &Path, pinned_cwd: Option<std::os::fd::RawFd>) -> Result<Vec<u8>> {
    let mut entries = Vec::new();
    for flag in ["-v", "-f"] {
        let observed =
            source_bytes_with_fd(path, pinned_cwd, &["ls-files", "--stage", flag, "-z"])?;
        entries.extend_from_slice(&(observed.len() as u64).to_le_bytes());
        entries.extend_from_slice(&observed);
    }
    Ok(entries)
}

fn source_bytes_with_fd(
    path: &Path,
    pinned_cwd: Option<std::os::fd::RawFd>,
    args: &[&str],
) -> Result<Vec<u8>> {
    use std::os::unix::process::CommandExt;

    let mut command = if pinned_cwd.is_some() {
        gitio::git_command()
    } else {
        gitio::git_command_for(path)
    };
    command.args(args).env("GIT_OPTIONAL_LOCKS", "0");
    if let Some(fd) = pinned_cwd {
        command.env_remove("PWD");
        // SAFETY: `fchdir` is async-signal-safe and `fd` remains open in the
        // parent for the duration of `counted_output` (closing on exec via CLOEXEC).
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    } else {
        command.current_dir(path);
    }
    let output = command.counted_output()?;
    if !output.status.success() {
        bail!(
            "cannot observe worktree preparation source: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(output.stdout)
}

fn read_config_text(
    path: &Path,
    pinned_cwd: Option<std::os::fd::RawFd>,
) -> std::io::Result<String> {
    let Some(dir_fd) = pinned_cwd else {
        return fs::read_to_string(path.join(CONFIG));
    };
    use std::ffi::CString;
    use std::io::Read;
    use std::os::fd::{FromRawFd, OwnedFd};

    let arc_name = CString::new(".arc").expect("static name has no NUL");
    // SAFETY: `dir_fd` is a valid open directory fd.
    let arc_fd = unsafe {
        libc::openat(
            dir_fd,
            arc_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if arc_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `arc_fd` is freshly opened and owned exclusively here.
    let arc_dir = unsafe { OwnedFd::from_raw_fd(arc_fd) };
    let file_name = CString::new("worktrees.toml").expect("static name has no NUL");
    // SAFETY: `arc_dir` is a valid open directory fd.
    let fd = unsafe {
        libc::openat(
            arc_dir.as_raw_fd(),
            file_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is freshly opened and owned exclusively here.
    let mut file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            ".arc/worktrees.toml is not a regular file",
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

/// Reserve the shared cache before creating the branch. Only path-stable
/// hooks require it: source-bound preparation can always continue cold.
/// Build storage is still acquired without waiting, so this reservation
/// cannot wait on a writer that already holds the build lease.
pub(crate) fn reserve_slot_cache(cwd: &Path, base: &str) -> Result<Option<File>> {
    let Some(text) = gitio::file_at(cwd, base, CONFIG)? else {
        return Ok(None);
    };
    let Ok(Some((hook, timeout))) = configuration(&text) else {
        // Preparation in the populated checkout diagnoses malformed hooks.
        return Ok(None);
    };
    if hook.mode != Mode::PathStable || hook.command.is_none() {
        return Ok(None);
    }
    let cache = owned_cache(&gitio::common_dir(cwd)?, &cache_key(&hook, timeout))?;
    let file = open_lease(&cache.join("lease"), "preparation cache")?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            let bound = crate::slots::HANDOFF;
            eprintln!(
                "waiting for shared preparation cache (up to {}s)",
                bound.as_secs()
            );
            if !crate::exclusive::wait_for_lock(&file, Instant::now() + bound)? {
                bail!("preparation cache lease is busy; retry begin when preparation finishes");
            }
        }
        Err(error) => return Err(error).context("cannot lease preparation cache"),
    }
    gitio::forget_answers();
    Ok(Some(file))
}

/// Prepare a checkout. Source-bound cache failures continue cold; persistent
/// storage failures and source, index or HEAD mutations refuse further use.
pub fn prepare(path: &Path) -> Result<()> {
    prepare_reserved(path, None)
}

pub(crate) fn prepare_reserved(path: &Path, cache: Option<File>) -> Result<()> {
    let text = match fs::read_to_string(path.join(CONFIG)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("cannot read .arc/worktrees.toml"),
    };
    let hook = match configuration(&text) {
        Ok(Some(hook)) => hook,
        Ok(None) => return Ok(()),
        Err(error) => {
            if explicit_mode(&text)? {
                return Err(error);
            }
            cold(&format!("{error:#}"));
            return Ok(());
        }
    };
    let path = fs::canonicalize(path).context("cannot resolve preparation checkout")?;
    if hook.0.mode == Mode::PathStable {
        if stable::prepare(&path, &hook, cache)? {
            crate::slots::record_built(&path)?;
        }
        return Ok(());
    }
    let before = Source::observe(&path)?;
    let outcome = run(&path, &before, &hook);
    if let Err(error) = &outcome {
        if error.is::<crate::interruption::Interrupted>() {
            return Err(outcome.unwrap_err());
        }
    }
    if Source::observe(&path)? != before {
        return Err(SourceMutation(String::new()).into());
    }
    if let Err(error) = outcome {
        cold_storage(&path, &before, &hook)?;
        cold(&format!("{error:#}"));
    } else {
        eprintln!("worktree preparation: prepared source tree {}", before.tree);
        crate::slots::record_built(&path)?;
    }
    Ok(())
}

/// Where a checkout's prepared outputs live, for a slot whose toolchain
/// identity changed.
pub(crate) enum Storage {
    /// Outputs live in the checkout or arc-owned storage keyed by it.
    Owned,
    /// A project directory outside the checkout that arc does not own.
    External(PathBuf),
}

/// Classify the storage `.arc/worktrees.toml` in `path` declares.
pub(crate) fn storage(path: &Path) -> Result<Storage> {
    let text = match fs::read_to_string(path.join(CONFIG)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Storage::Owned),
        Err(error) => return Err(error).context("cannot read .arc/worktrees.toml"),
    };
    Ok(match configuration(&text)? {
        Some((hook, _)) if hook.mode == Mode::PathStable => match &hook.directory {
            Some(directory) => Storage::External(directory.clone()),
            None => Storage::Owned,
        },
        _ => Storage::Owned,
    })
}

/// Remove the arc-owned prepared outputs keyed by checkout `path`: its
/// source-bound receipts and builds, and its path-stable storage under the
/// Git common directory. A busy path-stable lease refuses.
pub(crate) fn clear_owned_storage(path: &Path) -> Result<Vec<PathBuf>> {
    let mut removed = Vec::new();
    let admin = gitio::worktree_admin_dir(path)?;
    for name in ["arc-warm-build", "arc-cold-build"] {
        let directory = admin.join(name);
        if fs::symlink_metadata(&directory).is_ok() {
            fs::remove_dir_all(&directory)
                .with_context(|| format!("cannot remove {}", directory.display()))?;
            removed.push(directory);
        }
    }
    let common = fs::canonicalize(gitio::common_dir(path)?)?;
    let build = common
        .join("arc/cache/path-stable-worktrees")
        .join(source_path_key(&fs::canonicalize(path)?));
    if fs::symlink_metadata(&build).is_ok() {
        let _lease = acquire_lease(&stable::lease_path(&build)?, "path-stable build")?;
        fs::remove_dir_all(&build).with_context(|| format!("cannot remove {}", build.display()))?;
        let incomplete = stable::incomplete_path(&build)?;
        if fs::symlink_metadata(&incomplete).is_ok() {
            fs::remove_file(&incomplete)?;
        }
        removed.push(build);
    }
    Ok(removed)
}

/// Configure a slot's invalidation command with the gate environment,
/// without preparing or requiring complete preparation.
pub(crate) fn configure_invalidation(command: &mut Command, path: &Path) -> Result<CommandLease> {
    configure(command, path, Use::Invalidate)
}

fn explicit_mode(text: &str) -> Result<bool> {
    let value: toml::Value = toml::from_str(text).context("invalid .arc/worktrees.toml")?;
    Ok(value
        .get("prepare")
        .and_then(|prepare| prepare.get("mode"))
        .is_some_and(|mode| mode.as_str() != Some("source-bound")))
}

/// The slot pool `.arc/worktrees.toml` in `checkout` declares, if any. A
/// declared `[slots]` table that is malformed refuses: a pool is never
/// guessed. A file that is not TOML at all refuses only when `strict`.
pub fn slot_declaration(
    checkout: &Path,
    strict: bool,
) -> Result<Option<crate::slots::Declaration>> {
    let text = match fs::read_to_string(checkout.join(CONFIG)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("cannot read .arc/worktrees.toml"),
    };
    parse_slots(&text, strict)
}

pub(crate) fn parse_slots(text: &str, strict: bool) -> Result<Option<crate::slots::Declaration>> {
    let value: toml::Value = match toml::from_str(text) {
        Ok(value) => value,
        Err(error) if strict => {
            return Err(error).context("invalid .arc/worktrees.toml");
        }
        Err(_) => return Ok(None),
    };
    if value.get("slots").is_none() {
        return Ok(None);
    }
    let config: Configuration = toml::from_str(text).context("invalid .arc/worktrees.toml")?;
    config
        .slots
        .map(crate::slots::Declaration::validated)
        .transpose()
}

/// Whether `.arc/worktrees.toml` in `checkout` names a `[prepare]` command,
/// which runs before every gate in the evaluated checkout.
pub fn declares_prepare_command(checkout: &Path) -> bool {
    fs::read_to_string(checkout.join(CONFIG))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|value| {
            value
                .get("prepare")?
                .get("command")?
                .as_str()
                .map(str::to_owned)
        })
        .is_some_and(|command| !command.trim().is_empty())
}

/// Disposable diagnostics have no stable cache or persistent build directory.
pub(crate) fn disposable_preparation(text: &str) -> Result<Option<(String, u64)>> {
    configuration(text)?
        .map(|(hook, timeout)| {
            anyhow::ensure!(
                hook.mode == Mode::SourceBound,
                "persistent preparation unsupported"
            );
            Ok((
                hook.command.context("missing preparation command")?,
                timeout,
            ))
        })
        .transpose()
}

fn configuration(text: &str) -> Result<Option<(Hook, u64)>> {
    let config: Configuration = toml::from_str(text).context("invalid .arc/worktrees.toml")?;
    let Some(prepare) = config.prepare else {
        return Ok(None);
    };
    if prepare
        .command
        .as_ref()
        .is_some_and(|command| command.trim().is_empty())
    {
        bail!("worktree preparation command is empty");
    }
    if prepare.mode == Mode::SourceBound {
        if prepare.command.is_none() {
            bail!("source-bound worktree preparation requires a command");
        }
        if prepare.directory.is_some() {
            bail!("worktree preparation directory requires path-stable mode");
        }
    }
    if prepare
        .directory
        .as_ref()
        .is_some_and(|directory| directory.as_os_str().is_empty())
    {
        bail!("worktree preparation directory is empty");
    }
    let timeout = prepare
        .timeout
        .as_deref()
        .map(crate::commands::parse_duration)
        .transpose()?
        .unwrap_or(30);
    if timeout == 0 {
        bail!("worktree preparation timeout must be positive");
    }
    Ok(Some((prepare, timeout)))
}

fn cold(reason: &str) {
    eprintln!("warning: worktree preparation unavailable; continuing cold: {reason}");
}

/// Prepare and configure a gate while retaining its build-directory lease.
pub fn prepare_command(command: &mut Command, path: &Path) -> Result<CommandLease> {
    configure(command, path, Use::Gate)
}

/// Stable kernel-pinned reference to an owned isolated checkout so preparation
/// never re-resolves either the source tree or Git administrative directories
/// through a mutable checkout pathname.
#[derive(Clone, Copy)]
pub(crate) struct PinnedCheckout<'a> {
    pub(crate) dir_fd: std::os::fd::RawFd,
    pub(crate) admin: &'a Path,
    pub(crate) common: &'a Path,
}

fn dup_cloexec(fd: std::os::fd::RawFd) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;

    // SAFETY: `fd` is a valid open descriptor owned by the caller.
    let duped = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if duped < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `duped` is freshly created and owned exclusively here.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(duped) })
}

/// Expose a kernel-pinned path to the open directory descriptor held by this
/// `arc` process. Addressing `/proc/<arc_pid>/fd/<fd>` works across arbitrary
/// descendant processes even when runtimes such as Python close inherited file
/// descriptors by default (`close_fds=True`), while keeping resolution pinned
/// to the original directory inode across moves and replacements.
fn source_env_path(path: &Path, pinned_source_fd: Option<std::os::fd::RawFd>) -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(fd) = pinned_source_fd {
        let proc_fd = PathBuf::from(format!("/proc/{}/fd/{fd}", std::process::id()));
        if fs::metadata(&proc_fd).is_ok_and(|meta| meta.is_dir()) {
            return proc_fd;
        }
    }
    let _ = pinned_source_fd;
    path.to_path_buf()
}

/// Prepared storage held across probing and gate execution for an isolated
/// checkout so preparation and consumption stay under one continuous lease.
#[derive(Default)]
pub(crate) struct PreparedStorage {
    inner: Option<PreparedInner>,
}

struct PreparedInner {
    path: PathBuf,
    revision: String,
    tree: String,
    cache: PathBuf,
    build: PathBuf,
    lease: CommandLease,
    pinned_source: Option<std::os::fd::OwnedFd>,
}

impl PreparedStorage {
    fn from_parts(
        path: PathBuf,
        revision: String,
        tree: String,
        cache: PathBuf,
        build: PathBuf,
        lease: CommandLease,
        pinned_source: Option<std::os::fd::OwnedFd>,
    ) -> Self {
        Self {
            inner: Some(PreparedInner {
                path,
                revision,
                tree,
                cache,
                build,
                lease,
                pinned_source,
            }),
        }
    }

    pub(crate) fn configure(&self, command: &mut Command) {
        let Some(inner) = &self.inner else {
            return;
        };
        let pinned_fd = inner.pinned_source.as_ref().map(AsRawFd::as_raw_fd);
        let env_path = source_env_path(&inner.path, pinned_fd);
        command
            .envs(environment(
                &env_path,
                &inner.revision,
                &inner.tree,
                &inner.cache,
                &inner.build,
            ))
            .env_remove("CARGO_TARGET_DIR")
            .env("GIT_OPTIONAL_LOCKS", "0");
        inner.lease.inherit(command);
    }
}

/// The resolved path-stable build directory `.arc/worktrees.toml` selects for
/// `path`, or `None` when preparation is absent or source-bound.
///
/// When `storage_key` is provided and no explicit `prepare.directory` is
/// configured, default path-stable storage is keyed by `storage_key` rather
/// than the ephemeral checkout path so unique per-run checkouts reuse warm
/// build outputs per logical slot.
pub(crate) fn resolved_build_directory(
    path: &Path,
    storage_key: Option<&Path>,
    pinned: Option<PinnedCheckout<'_>>,
) -> Result<Option<PathBuf>> {
    let text = match read_config_text(path, pinned.map(|p| p.dir_fd)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("cannot read .arc/worktrees.toml"),
    };
    let (hook, _) = match configuration(&text) {
        Ok(Some(configuration)) => configuration,
        Ok(None) => return Ok(None),
        Err(error) => {
            if explicit_mode(&text)? {
                return Err(error);
            }
            return Ok(None);
        }
    };
    if hook.mode != Mode::PathStable {
        return Ok(None);
    }
    let path = fs::canonicalize(path).context("cannot resolve preparation checkout")?;
    Ok(Some(stable::resolved_build_directory_for(
        &path,
        storage_key,
        pinned,
        &hook,
    )?))
}

/// Prepare an isolated checkout and hold its build storage lease until the
/// returned guard is dropped.
///
/// Waits with interruption checks on cross-process build and preparation-cache
/// leases so concurrent parallel verification invocations serialize shared
/// storage cleanly and distinct build directories overlap once cache work ends.
pub(crate) fn prepare_isolated(
    path: &Path,
    storage_key: Option<&Path>,
    pinned: Option<PinnedCheckout<'_>>,
    verify_ownership: Option<&dyn Fn() -> Result<()>>,
) -> Result<PreparedStorage> {
    crate::interruption::check()?;
    if let Some(check) = verify_ownership {
        check()?;
    }
    let text = match read_config_text(path, pinned.map(|p| p.dir_fd)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PreparedStorage::default());
        }
        Err(error) => return Err(error).context("cannot read .arc/worktrees.toml"),
    };
    let (hook, timeout) = match configuration(&text) {
        Ok(Some(configuration)) => configuration,
        Ok(None) => return Ok(PreparedStorage::default()),
        Err(error) => {
            if explicit_mode(&text)? {
                return Err(error);
            }
            cold(&format!("{error:#}"));
            return Ok(PreparedStorage::default());
        }
    };
    let path = fs::canonicalize(path).context("cannot resolve preparation checkout")?;
    crate::interruption::check()?;
    let owned_source_fd = pinned
        .map(|pin| dup_cloexec(pin.dir_fd))
        .transpose()
        .context("cannot duplicate pinned source directory descriptor")?;
    let source_fd = owned_source_fd.as_ref().map(AsRawFd::as_raw_fd);
    if hook.mode == Mode::PathStable {
        return stable::prepare_and_hold(
            &path,
            storage_key,
            pinned,
            owned_source_fd,
            verify_ownership,
            &(hook, timeout),
        );
    }
    let before = Source::observe_with_fd(&path, source_fd)?;
    let outcome = run_with_wait(
        &path,
        &before,
        &(hook, timeout),
        true,
        pinned,
        source_fd,
        verify_ownership,
    );
    if let Err(error) = &outcome {
        if error.is::<crate::interruption::Interrupted>() {
            return Err(outcome.unwrap_err());
        }
    }
    if Source::observe_with_fd(&path, source_fd)? != before {
        return Err(SourceMutation(String::new()).into());
    }
    if let Some(check) = verify_ownership {
        check()?;
    }
    let (hook, timeout) = configuration(&text)?.context("preparation configuration disappeared")?;
    if let Err(error) = outcome {
        cold_storage_with_admin(&path, pinned.map(|p| p.admin), &before, &(hook, timeout))?;
        cold(&format!("{error:#}"));
    } else {
        eprintln!("worktree preparation: prepared source tree {}", before.tree);
        if pinned.is_none() {
            crate::slots::record_built(&path)?;
        }
    }
    let (hook, timeout) = configuration(&text)?.context("preparation configuration disappeared")?;
    let key = cache_key(&hook, timeout);
    let source = Source::observe_with_fd(&path, source_fd)?;
    let common = match pinned {
        Some(pin) => pin.common.to_path_buf(),
        None => gitio::common_dir(&path)?,
    };
    let cache = common.join("arc/cache/worktrees").join(&key);
    let admin = match pinned {
        Some(pin) => pin.admin.to_path_buf(),
        None => gitio::worktree_admin_dir(&path)?,
    };
    let source_path = source_path_key(&path);
    let mut build = admin
        .join("arc-warm-build")
        .join(&key)
        .join(&source_path)
        .join(&source.tree);
    let identity = preparation_identity(&source);
    if !already_prepared(&build.join("prepared"), &identity).unwrap_or(false) {
        build = admin
            .join("arc-cold-build")
            .join(invocation_key())
            .join(&key)
            .join(source_path)
            .join(&source.tree);
    }
    Ok(PreparedStorage::from_parts(
        path,
        source.revision,
        source.tree,
        cache.clone(),
        build.clone(),
        CommandLease {
            files: Vec::new(),
            build_lease: None,
            storage: Some(CommandStorage {
                build,
                cache,
                owned_build: true,
            }),
        },
        owned_source_fd,
    ))
}

/// Configure a probe without running preparation, retaining its storage lease.
pub fn configure_command(command: &mut Command, path: &Path) -> Result<CommandLease> {
    configure(command, path, Use::Probe)
}

/// What a configured command does with prepared storage.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// Prepare first, then use the outputs.
    Gate,
    /// Use outputs only when preparation completed.
    Probe,
    /// Discard outputs, whatever their state.
    Invalidate,
}

fn configure(command: &mut Command, path: &Path, usage: Use) -> Result<CommandLease> {
    let prepare_first = usage == Use::Gate;
    let text = match fs::read_to_string(path.join(CONFIG)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CommandLease::default())
        }
        Err(error) => return Err(error).context("cannot read .arc/worktrees.toml"),
    };
    let (hook, timeout) = match configuration(&text) {
        Ok(Some(configuration)) => configuration,
        Ok(None) => return Ok(CommandLease::default()),
        Err(error) => {
            if explicit_mode(&text)? {
                return Err(error);
            }
            cold(&format!("{error:#}"));
            return Ok(CommandLease::default());
        }
    };
    let path = fs::canonicalize(path)?;
    if hook.mode == Mode::PathStable {
        return stable::configure(command, &path, &(hook, timeout), usage);
    }
    if prepare_first {
        prepare(&path)?;
    }
    let key = cache_key(&hook, timeout);
    let source = Source::observe(&path)?;
    let cache = gitio::common_dir(&path)?
        .join("arc/cache/worktrees")
        .join(&key);
    let admin = gitio::worktree_admin_dir(&path)?;
    let source_path = source_path_key(&path);
    let mut build = admin
        .join("arc-warm-build")
        .join(&key)
        .join(&source_path)
        .join(&source.tree);
    let identity = preparation_identity(&source);
    if !already_prepared(&build.join("prepared"), &identity).unwrap_or(false) {
        build = admin
            .join("arc-cold-build")
            .join(invocation_key())
            .join(&key)
            .join(source_path)
            .join(&source.tree);
    }
    command.storage(CommandStorage {
        build: build.clone(),
        cache: cache.clone(),
        owned_build: true,
    });
    command
        .envs(environment(
            &path,
            &source.revision,
            &source.tree,
            &cache,
            &build,
        ))
        .env_remove("CARGO_TARGET_DIR")
        .env("GIT_OPTIONAL_LOCKS", "0");
    Ok(CommandLease::default())
}

fn cache_key(hook: &Hook, timeout: u64) -> String {
    hex::encode(Sha256::digest(
        format!("{}\n{timeout}", hook.command.as_deref().unwrap_or_default()).as_bytes(),
    ))
}

fn source_path_key(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    hex::encode(Sha256::digest(path.as_os_str().as_bytes()))
}

fn preparation_identity(source: &Source) -> String {
    format!("arc-worktree-prepared/1\n{}\n", source.fingerprint())
}

fn invocation_key() -> &'static str {
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(|| ulid::Ulid::new().to_string())
}

fn cold_storage(path: &Path, source: &Source, config: &(Hook, u64)) -> Result<PathBuf> {
    cold_storage_with_admin(path, None, source, config)
}

fn cold_storage_with_admin(
    path: &Path,
    pinned_admin: Option<&Path>,
    source: &Source,
    (hook, timeout): &(Hook, u64),
) -> Result<PathBuf> {
    let admin = match pinned_admin {
        Some(admin) => admin.to_path_buf(),
        None => gitio::worktree_admin_dir(path)?,
    };
    let root = private_directory(&admin, "arc-cold-build")?;
    let invocation = private_directory(&root, invocation_key())?;
    let config = private_directory(&invocation, &cache_key(hook, *timeout))?;
    let source_path = private_directory(&config, &source_path_key(path))?;
    private_directory(&source_path, &source.tree)
}

fn environment(
    path: &Path,
    revision: &str,
    tree: &str,
    cache: &Path,
    build: &Path,
) -> Vec<(&'static str, OsString)> {
    vec![
        ("ARC_WORKTREE_PATH", path.as_os_str().to_owned()),
        ("ARC_WORKTREE_REVISION", revision.into()),
        ("ARC_WORKTREE_TREE", tree.into()),
        ("ARC_WORKTREE_CACHE", cache.as_os_str().to_owned()),
        ("ARC_WORKTREE_BUILD", build.as_os_str().to_owned()),
    ]
}

fn private_directory(parent: &Path, name: &str) -> Result<PathBuf> {
    let path = parent.join(name);
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot create {}", path.display()))
        }
    }
    if !fs::symlink_metadata(&path)?.file_type().is_dir() {
        bail!(
            "preparation directory {} is not a real directory",
            path.display()
        );
    }
    Ok(path)
}

fn owned_cache(common: &Path, key: &str) -> Result<PathBuf> {
    let arc = private_directory(common, "arc")?;
    let cache = private_directory(&arc, "cache")?;
    let root = private_directory(&cache, "worktrees")?;
    let cache = private_directory(&root, key)?;
    let marker = format!("arc-worktree-cache/1\n{key}\n");
    owned_marker(&cache.join("owner"), &marker)?;
    Ok(cache)
}

fn owned_marker(path: &Path, marker: &str) -> Result<()> {
    use std::io::Write;

    let parent = path
        .parent()
        .context("preparation cache ownership path has no parent")?;
    let name = path
        .file_name()
        .context("preparation cache ownership path has no filename")?
        .to_string_lossy();
    let temporary = parent.join(format!(".{name}.tmp.{}", ulid::Ulid::new()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)
        .context("cannot stage preparation cache ownership")?;
    let staged = (|| -> std::io::Result<()> {
        file.write_all(marker.as_bytes())?;
        file.flush()?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = staged {
        let _ = fs::remove_file(&temporary);
        return Err(error).context("cannot write preparation cache ownership");
    }
    // Publish atomically without overwriting an existing file so no concurrent
    // reader can ever observe an empty or partially written ownership marker.
    let linked = fs::hard_link(&temporary, path);
    let _ = fs::remove_file(&temporary);
    match linked {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(path)?.file_type().is_file()
                || fs::read_to_string(path)? != marker
            {
                bail!(
                    "preparation cache ownership does not match at {}",
                    path.display()
                );
            }
            Ok(())
        }
        Err(error) => Err(error).context("cannot publish preparation cache ownership"),
    }
}

fn already_prepared(path: &Path, identity: &str) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {
            let text = fs::read_to_string(path)?;
            if !text.starts_with("arc-worktree-prepared/1\n") {
                bail!(
                    "preparation receipt ownership does not match at {}",
                    path.display()
                );
            }
            Ok(text == identity)
        }
        Ok(_) => bail!(
            "preparation receipt {} is not a regular file",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("cannot read preparation receipt"),
    }
}

fn record_prepared(build: &Path, identity: &str) -> Result<()> {
    use std::io::Write;

    let temporary = build.join(format!("prepared-{}", ulid::Ulid::new()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(identity.as_bytes())?;
        fs::rename(&temporary, build.join("prepared"))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn lease_with_mode(cache: &Path, wait: bool) -> Result<File> {
    acquire_lease_with_mode(&cache.join("lease"), "preparation cache", wait)
}

fn acquire_lease(path: &Path, kind: &str) -> Result<File> {
    acquire_lease_with_mode(path, kind, false)
}

fn open_lease(path: &Path, kind: &str) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.file_type().is_file() {
        bail!("{kind} lease is not a regular file");
    }
    Ok(file)
}

fn acquire_lease_with_mode(path: &Path, kind: &str, wait: bool) -> Result<File> {
    let file = open_lease(path, kind)?;
    loop {
        if wait {
            crate::interruption::check()?;
        }
        // SAFETY: the descriptor belongs to `file`, which holds the lease until
        // preparation has finished and all owned children have been collected.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            gitio::forget_answers();
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            if !wait {
                bail!("{kind} lease is busy");
            }
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        if error.kind() == std::io::ErrorKind::Interrupted {
            if wait {
                crate::interruption::check()?;
            }
            continue;
        }
        return Err(error).with_context(|| format!("cannot lease {kind}"));
    }
}

fn run(path: &Path, source: &Source, config: &(Hook, u64)) -> Result<()> {
    run_with_wait(path, source, config, false, None, None, None)
}

#[allow(clippy::too_many_arguments)]
fn run_with_wait(
    path: &Path,
    source: &Source,
    (hook, timeout): &(Hook, u64),
    wait: bool,
    pinned: Option<PinnedCheckout<'_>>,
    pinned_source_fd: Option<std::os::fd::RawFd>,
    verify_ownership: Option<&dyn Fn() -> Result<()>>,
) -> Result<()> {
    let key = cache_key(hook, *timeout);
    let common = match pinned {
        Some(pin) => pin.common.to_path_buf(),
        None => gitio::common_dir(path)?,
    };
    let cache = owned_cache(&common, &key)?;
    let lease = CommandLease {
        files: vec![lease_with_mode(&cache, wait)?],
        build_lease: None,
        storage: None,
    };
    let admin = match pinned {
        Some(pin) => pin.admin.to_path_buf(),
        None => gitio::worktree_admin_dir(path)?,
    };
    let build_root = private_directory(&admin, "arc-warm-build")?;
    let builds = private_directory(&build_root, &key)?;
    let sources = private_directory(&builds, &source_path_key(path))?;
    let build = private_directory(&sources, &source.tree)?;
    owned_marker(
        &build.join("source"),
        &format!(
            "arc-worktree-build/1\n{}\n{}\n{key}\n",
            path.display(),
            source.tree
        ),
    )?;
    let mut lease = lease;
    lease.storage = Some(CommandStorage {
        build: build.clone(),
        cache: cache.clone(),
        owned_build: true,
    });
    let identity = preparation_identity(source);
    if already_prepared(&build.join("prepared"), &identity)? {
        return Ok(());
    }
    run_hook(
        path,
        pinned_source_fd,
        source,
        hook.command
            .as_deref()
            .context("preparation command unavailable")?,
        *timeout,
        &cache,
        &build,
        &lease,
    )?;
    if let Some(check) = verify_ownership {
        check()?;
    }
    record_prepared(&build, &identity)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_hook(
    path: &Path,
    pinned_source_fd: Option<std::os::fd::RawFd>,
    source: &Source,
    hook_command: &str,
    timeout: u64,
    cache: &Path,
    build: &Path,
    lease: &CommandLease,
) -> Result<()> {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(timeout))
        .context("worktree preparation timeout is too large")?;
    let (mut shell, _) = crate::slots::measured_shell(path)?;
    let env_path = source_env_path(path, pinned_source_fd);
    let command = &mut shell.command;
    command
        .args(["-c", hook_command])
        .current_dir(build)
        .envs(environment(
            &env_path,
            &source.revision,
            &source.tree,
            cache,
            build,
        ))
        .env_remove("CARGO_TARGET_DIR")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .detached_session();
    lease.inherit(command);
    let _watch = crate::interruption::Watch::start().context("cannot watch for interruption")?;
    crate::interruption::check()?;
    let mut child = shell.spawn().context("cannot start worktree preparation")?;
    let stdout = child
        .child()
        .stdout
        .take()
        .context("preparation stdout unavailable")?;
    let stderr = child
        .child()
        .stderr
        .take()
        .context("preparation stderr unavailable")?;
    let out = std::thread::spawn(move || {
        process_group::read_tail(stdout, process_group::STDERR_TAIL_BYTES)
    });
    let err = std::thread::spawn(move || {
        process_group::read_tail(stderr, process_group::STDERR_TAIL_BYTES)
    });
    let mut exited = false;
    let mut timed_out = false;
    loop {
        if !exited {
            exited = child
                .leader_exited()
                .context("cannot observe worktree preparation")?;
        }
        if (exited && out.is_finished() && err.is_finished())
            || crate::interruption::check().is_err()
        {
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = child
        .stop()
        .context("cannot stop worktree preparation's process group")?;
    crate::gate_work::record_tree_cpu(&child.observation.timing);
    crate::interruption::check()?;
    let out =
        process_group::join_before_deadline(out, Some(deadline), "preparation stdout reader")?
            .transpose()?
            .unwrap_or_default();
    let err =
        process_group::join_before_deadline(err, Some(deadline), "preparation stderr reader")?
            .transpose()?
            .unwrap_or_default();
    if timed_out {
        bail!("preparation exceeded {timeout}s; its process group was stopped");
    }
    if !(exited && status.success()) {
        bail!("preparation failed: {}{}", out.trim(), err.trim());
    }
    let after = Source::observe(path)?;
    if after != *source {
        bail!(
            "worktree preparation changed source, index, HEAD or untracked source paths: {}",
            source.changed_fields(&after)
        );
    }
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    reason = "Lease witnesses use inert operator programs under fixture ownership."
)]
mod tests {
    use super::*;

    #[test]
    fn owned_marker_publishes_atomically_under_concurrency_and_refuses_mismatch() {
        let directory = tempfile::tempdir().unwrap();
        let marker = "arc-worktree-cache/1\ndeadbeef\n";
        for round in 0..8 {
            let path = directory.path().join(format!("owner-{round}"));
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(12));
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..12)
                    .map(|_| {
                        let path = path.as_path();
                        let barrier = barrier.clone();
                        scope.spawn(move || {
                            barrier.wait();
                            owned_marker(path, marker)
                        })
                    })
                    .collect();
                for handle in handles {
                    handle.join().unwrap().unwrap();
                }
            });
            assert_eq!(fs::read_to_string(&path).unwrap(), marker);
        }
        let mismatched = directory.path().join("owner-mismatch");
        fs::write(&mismatched, "arc-worktree-cache/1\nother\n").unwrap();
        let error = owned_marker(&mismatched, marker).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("preparation cache ownership does not match"),
            "{error:#}"
        );
    }

    /// A lease belongs to the owned child only. Clearing CLOEXEC in the
    /// parent lets a concurrent unrelated exec keep mutable storage busy.
    #[test]
    fn lease_inheritance_is_scoped_to_the_owned_command() {
        let directory = tempfile::tempdir().unwrap();
        let guard = CommandLease {
            files: vec![lease_with_mode(directory.path(), false).unwrap()],
            build_lease: None,
            storage: None,
        };
        let descriptor = guard.files[0].as_raw_fd();
        let mut owned = crate::project_command::operator("sh");
        owned
            .args(["-c", "test -e \"/proc/self/fd/$LEASE_FD\""])
            .env("LEASE_FD", descriptor.to_string());
        guard.inherit(&mut owned);
        let mut unrelated = crate::project_command::operator("sh");
        unrelated
            .args(["-c", "test ! -e \"/proc/self/fd/$LEASE_FD\""])
            .env("LEASE_FD", descriptor.to_string());
        std::thread::scope(|scope| {
            let owned = scope.spawn(move || owned.status().unwrap());
            let unrelated = scope.spawn(move || unrelated.status().unwrap());
            assert!(
                owned.join().unwrap().success(),
                "owned child lost its lease descriptor"
            );
            assert!(
                unrelated.join().unwrap().success(),
                "unrelated child inherited a foreign lease"
            );
        });
        // SAFETY: guard retains this regular file descriptor.
        let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "parent descriptor became inheritable"
        );
    }
}
