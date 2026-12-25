use super::*;
use crate::operation_println as println;

pub(super) const PARALLEL_SCRATCH_NAMESPACE: &str = ".arc-parallel";

pub(super) const PARALLEL_SCRATCH_OWNER_FILE: &str = "arc-parallel-scratch-owner";

pub(super) const MAX_PARALLEL_SCRATCH_SLOTS: usize = 256;

/// Stable, filesystem-safe base name for one gate's temporary parallel worktree
/// inside the `.arc-parallel` namespace.
///
/// Reusing the lowest free slot path across sequential runs lets path-stable
/// preparation keep its build directory warm while concurrent invocations take
/// distinct locked slots and never collide.
pub(super) fn parallel_scratch_base(
    common_dir: &Path,
    repo_name: &str,
    slug: &str,
    gate: &str,
) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;

    let sanitize = |raw: &str, max: usize, fallback: &str| -> String {
        let cleaned: String = raw
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' {
                    ch
                } else {
                    '-'
                }
            })
            .take(max)
            .collect();
        let trimmed = cleaned.trim_matches('-');
        if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    let mut digest = Sha256::new();
    digest.update(common_dir.as_os_str().as_bytes());
    digest.update([0]);
    digest.update(slug.as_bytes());
    digest.update([0]);
    digest.update(gate.as_bytes());
    let hash = hex::encode(digest.finalize());
    format!(
        "{}-{}-{}-{}",
        sanitize(repo_name, 24, "repo"),
        sanitize(slug, 24, "change"),
        sanitize(gate, 24, "gate"),
        &hash[..12]
    )
}

pub(super) fn normalize_scratch_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in config::resolved(path).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

pub(super) fn parallel_scratch_owner_marker(common_dir: &Path, path: &Path, token: &str) -> String {
    format!(
        "arc-parallel-scratch/2\n{}\n{}\n{}\n",
        common_dir.display(),
        path.display(),
        token
    )
}

pub(super) fn is_detached_oid(head_contents: &str) -> bool {
    let trimmed = head_contents.trim();
    !trimmed.starts_with("ref:")
        && trimmed.len() >= 40
        && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn resolve_git_link(base: &Path, recorded: &Path) -> PathBuf {
    if recorded.is_relative() {
        base.join(recorded)
    } else {
        recorded.to_path_buf()
    }
}

pub(super) fn git_paths_match(left: &Path, right: &Path) -> bool {
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        return a == b;
    }
    normalize_scratch_path(left) == normalize_scratch_path(right)
}

pub(super) fn path_matches_dir_identity(path: &Path, dev: u64, ino: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_dir() && meta.dev() == dev && meta.ino() == ino,
        Err(_) => false,
    }
}

/// Run a Git command in its own process group so SIGINT/SIGTERM/SIGHUP stops
/// and reaps Git and any blocked hook descendants immediately. Returns the
/// reaped status and stderr tail before checking interruption so callers can
/// adopt and clean up resources that Git already created before cancellation.
pub(super) fn run_interruptible_git_status(
    cwd: &Path,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String)> {
    run_interruptible_git_inner(Some(cwd), None, args)
}

/// Run a Git command bound directly to an open directory descriptor via
/// `fchdir(2)` in `pre_exec`, so path replacement at the worktree pathname
/// cannot redirect Git onto a different checkout.
pub(super) fn run_interruptible_git_at_fd(dir_fd: std::os::fd::RawFd, args: &[&str]) -> Result<()> {
    let (status, stderr_tail) = run_interruptible_git_inner(None, Some(dir_fd), args)?;
    crate::interruption::check()?;
    if !status.success() {
        bail!("git {} failed: {}", args.join(" "), stderr_tail.trim());
    }
    Ok(())
}

pub(super) fn run_interruptible_git_inner(
    cwd: Option<&Path>,
    dir_fd: Option<std::os::fd::RawFd>,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String)> {
    use std::os::unix::process::CommandExt;

    let _watch = crate::interruption::Watch::start().context("cannot watch for interruption")?;
    crate::interruption::check()?;
    let mut command = match cwd {
        Some(cwd) => gitio::git_command_for(cwd),
        None => gitio::git_command(),
    };
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    if let Some(fd) = dir_fd {
        command.env_remove("PWD");
        // SAFETY: `fchdir` is async-signal-safe and `fd` remains open in the
        // parent across `spawn` (closing automatically on `execve` via CLOEXEC).
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut group = crate::process_group::OwnedGroup::spawn(&mut command)
        .with_context(|| format!("cannot start git {}", args.join(" ")))?;
    let stdout = group
        .child()
        .stdout
        .take()
        .context("git stdout pipe unavailable")?;
    let stderr = group
        .child()
        .stderr
        .take()
        .context("git stderr pipe unavailable")?;
    let out = thread::spawn(move || {
        crate::process_group::read_tail(stdout, crate::process_group::STDERR_TAIL_BYTES)
    });
    let err = thread::spawn(move || {
        crate::process_group::read_tail(stderr, crate::process_group::STDERR_TAIL_BYTES)
    });
    let mut exited = false;
    loop {
        if !exited {
            exited = group
                .leader_exited()
                .with_context(|| format!("cannot observe git {}", args.join(" ")))?;
        }
        if (exited && out.is_finished() && err.is_finished())
            || crate::interruption::check().is_err()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let status = group
        .stop()
        .with_context(|| format!("cannot stop git {} process group", args.join(" ")))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let _ = crate::process_group::join_before_deadline(out, Some(deadline), "git stdout reader");
    let stderr_tail =
        crate::process_group::join_before_deadline(err, Some(deadline), "git stderr reader")?
            .transpose()?
            .unwrap_or_default();
    Ok((status, stderr_tail))
}

pub(super) fn git_at_fd(
    dir_fd: std::os::fd::RawFd,
    extra_env: Option<(&str, &str)>,
    args: &[&str],
) -> Result<String> {
    use crate::perf::Counted;
    use std::os::unix::process::CommandExt;

    let mut command = gitio::git_command();
    command.args(args).env_remove("PWD");
    if let Some((key, value)) = extra_env {
        command.env(key, value);
    }
    // SAFETY: `fchdir` is async-signal-safe and `dir_fd` remains open in the
    // parent across `counted_output` (closing automatically on `execve` via CLOEXEC).
    unsafe {
        command.pre_exec(move || {
            if libc::fchdir(dir_fd) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command
        .counted_output()
        .with_context(|| format!("cannot run git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(super) fn has_dot_git_at_fd(dir_fd: std::os::fd::RawFd) -> bool {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `dir_fd` is a valid open directory fd and `c".git"` is NUL-terminated.
    unsafe {
        libc::fstatat(
            dir_fd,
            c".git".as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        ) == 0
    }
}

pub(super) fn tracked_only_at_fd(dir_fd: std::os::fd::RawFd) -> bool {
    if !has_dot_git_at_fd(dir_fd) {
        return true;
    }
    git_at_fd(
        dir_fd,
        None,
        &["config", "--get", "status.showUntrackedFiles"],
    )
    .is_ok_and(|value| value.trim().eq_ignore_ascii_case("no"))
}

pub(super) fn worktree_tree_at_fd(dir_fd: std::os::fd::RawFd, admin: &Path) -> Result<String> {
    let index_path = admin.join(format!(
        "arc-scratch-index.{}",
        crate::ids::new_identifier()
    ));
    let index = index_path.display().to_string();
    let tracked_only = tracked_only_at_fd(dir_fd);
    let result = (|| {
        if tracked_only {
            let real_index = admin.join("index");
            if real_index.is_file() {
                std::fs::copy(&real_index, &index_path)
                    .with_context(|| format!("cannot copy index {}", real_index.display()))?;
            } else {
                let _ = git_at_fd(
                    dir_fd,
                    Some(("GIT_INDEX_FILE", &index)),
                    &["read-tree", "HEAD"],
                );
            }
            git_at_fd(dir_fd, Some(("GIT_INDEX_FILE", &index)), &["add", "-u"])?;
        } else {
            let _ = git_at_fd(
                dir_fd,
                Some(("GIT_INDEX_FILE", &index)),
                &["read-tree", "HEAD"],
            );
            git_at_fd(dir_fd, Some(("GIT_INDEX_FILE", &index)), &["add", "-A"])?;
        }
        git_at_fd(dir_fd, Some(("GIT_INDEX_FILE", &index)), &["write-tree"])
    })();
    let _ = std::fs::remove_file(&index_path);
    result
}

pub(super) fn dirt_at_fd(dir_fd: std::os::fd::RawFd) -> Result<gitio::Dirt> {
    let status = if tracked_only_at_fd(dir_fd) {
        git_at_fd(
            dir_fd,
            None,
            &["status", "--porcelain", "--untracked-files=no"],
        )?
    } else {
        git_at_fd(dir_fd, None, &["status", "--porcelain"])?
    };
    let mut dirt = gitio::Dirt::default();
    for line in status.lines().filter(|line| !line.trim().is_empty()) {
        if line.starts_with("??") {
            dirt.untracked = true;
        } else {
            dirt.tracked = true;
        }
    }
    Ok(dirt)
}

pub(super) fn head_at_fd(dir_fd: std::os::fd::RawFd) -> Result<String> {
    git_at_fd(dir_fd, None, &["rev-parse", "HEAD"])
}

pub(super) fn commit_tree_at_fd(dir_fd: std::os::fd::RawFd, revision: &str) -> Result<String> {
    git_at_fd(
        dir_fd,
        None,
        &["rev-parse", &format!("{revision}^{{tree}}")],
    )
}

pub(super) fn open_dir_nofollow(path: &Path) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `c_path` is a valid NUL-terminated path; returned fd is checked >= 0.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly opened valid descriptor owned exclusively here.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

pub(super) fn fstat_fd(fd: std::os::fd::RawFd) -> std::io::Result<(u64, u64)> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `fstat` writes into `stat` for a valid open file descriptor.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded and initialized `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    Ok((stat.st_dev as u64, stat.st_ino as u64))
}

pub(super) fn read_regular_file_at(
    dir_fd: std::os::fd::RawFd,
    name: &str,
) -> std::io::Result<String> {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::fd::FromRawFd;

    let c_name =
        CString::new(name).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `dir_fd` is a valid directory fd and `c_name` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is freshly opened and owned exclusively by `file`.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{name} is not a regular file"),
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

pub(super) fn unlink_at_ignore_not_found(
    dir_fd: std::os::fd::RawFd,
    name: &str,
) -> std::io::Result<()> {
    use std::ffi::CString;

    let c_name =
        CString::new(name).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `dir_fd` is open and `c_name` is a NUL-terminated basename.
    if unsafe { libc::unlinkat(dir_fd, c_name.as_ptr(), 0) } != 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(err);
        }
    }
    Ok(())
}

/// Atomically publish `bytes` to `dir/name` without overwriting an existing
/// file and without ever exposing a zero-byte or partial file.
pub(super) fn write_file_atomic_exclusive_in_dir(
    dir: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let temp = dir.join(format!(".{name}.tmp.{}", ulid::Ulid::new()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temp)
        .with_context(|| format!("cannot create {}", temp.display()))?;
    let written = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(error).with_context(|| format!("cannot write {}", temp.display()));
    }
    let link_result = std::fs::hard_link(&temp, dir.join(name));
    let _ = std::fs::remove_file(&temp);
    link_result.with_context(|| format!("cannot publish {}/{name}", dir.display()))?;
    Ok(())
}

/// Exclusive Git `<admin>/HEAD.lock` guard held across detached-HEAD
/// verification and destructive cleanup so concurrent `git switch -c` or branch
/// ref transactions cannot repurpose the checkout between check and removal.
pub(super) struct HeadLockGuard {
    admin_fd: std::os::fd::RawFd,
    armed: bool,
}

impl HeadLockGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HeadLockGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = unlink_at_ignore_not_found(self.admin_fd, "HEAD.lock");
        }
    }
}

pub(super) fn acquire_admin_head_lock(
    admin_fd: std::os::fd::RawFd,
) -> std::io::Result<HeadLockGuard> {
    use std::ffi::CString;
    use std::io::Write;
    use std::os::fd::FromRawFd;

    let c_name = CString::new("HEAD.lock").expect("static lock name contains no NUL");
    // SAFETY: `admin_fd` is a valid open directory fd and `c_name` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            admin_fd,
            c_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is freshly created and owned exclusively here.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let _ = file.write_all(b"arc-parallel-scratch-cleanup\n");
    let _ = file.flush();
    drop(file);
    Ok(HeadLockGuard {
        admin_fd,
        armed: true,
    })
}

/// Recursively remove every entry inside the open directory `dir_fd` strictly
/// relative to `dir_fd` (never following symlinks and never re-resolving paths).
/// When `skip_name` is provided, that top-level entry is left in place.
pub(super) fn remove_dir_contents_at(
    dir_fd: std::os::fd::RawFd,
    skip_name: Option<&[u8]>,
) -> std::io::Result<()> {
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // SAFETY: `dup` duplicates a valid open directory descriptor.
    let dup_fd = unsafe { libc::dup(dir_fd) };
    if dup_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: reset directory offset before `fdopendir`.
    unsafe {
        libc::lseek(dup_fd, 0, libc::SEEK_SET);
    }
    // SAFETY: `fdopendir` takes ownership of `dup_fd` on success.
    let dirp = unsafe { libc::fdopendir(dup_fd) };
    if dirp.is_null() {
        let error = std::io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so `dup_fd` is still open and owned here.
        unsafe {
            libc::close(dup_fd);
        }
        return Err(error);
    }
    let mut entries = Vec::new();
    let mut read_error = None;
    loop {
        // SAFETY: clear errno before `readdir` to distinguish EOF from error.
        let entry = unsafe {
            *libc::__errno_location() = 0;
            libc::readdir(dirp)
        };
        if entry.is_null() {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error().unwrap_or(0) != 0 {
                read_error = Some(err);
            }
            break;
        }
        // SAFETY: `d_name` is a NUL-terminated entry name inside `entry`.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        if skip_name.is_some_and(|skip| name.to_bytes() == skip) {
            continue;
        }
        entries.push(CString::from(name));
    }
    // SAFETY: `dirp` was returned by `fdopendir` and is closed exactly once.
    unsafe {
        libc::closedir(dirp);
    }
    if let Some(error) = read_error {
        return Err(error);
    }

    for name in entries {
        let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: `fstatat` inspects `name` relative to `dir_fd` without following symlinks.
        if unsafe {
            libc::fstatat(
                dir_fd,
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                continue;
            }
            return Err(err);
        }
        // SAFETY: `fstatat` succeeded and initialized `st`.
        let st = unsafe { st.assume_init() };
        let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        if is_dir {
            // SAFETY: open child directory relative to `dir_fd` without following symlinks.
            let mut child_fd = unsafe {
                libc::openat(
                    dir_fd,
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if child_fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    // SAFETY: make directory readable/traversable relative to `dir_fd`.
                    unsafe {
                        libc::fchmodat(dir_fd, name.as_ptr(), 0o700, 0);
                        child_fd = libc::openat(
                            dir_fd,
                            name.as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        );
                    }
                } else if err.kind() == std::io::ErrorKind::NotFound {
                    continue;
                } else {
                    return Err(err);
                }
            }
            if child_fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `child_fd` is a valid freshly opened descriptor.
            let child = unsafe { OwnedFd::from_raw_fd(child_fd) };
            remove_dir_contents_at(child.as_raw_fd(), None)?;
            drop(child);
            // SAFETY: remove now-empty child directory relative to `dir_fd`.
            if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    // SAFETY: restore write permission on `dir_fd` and retry.
                    unsafe {
                        libc::fchmod(dir_fd, 0o700);
                    }
                    if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                        let retry = std::io::Error::last_os_error();
                        if retry.kind() != std::io::ErrorKind::NotFound {
                            return Err(retry);
                        }
                    }
                } else if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err);
                }
            }
        } else {
            // SAFETY: unlink non-directory entry relative to `dir_fd`.
            if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), 0) } != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    // SAFETY: restore write permission on `dir_fd` and retry.
                    unsafe {
                        libc::fchmod(dir_fd, 0o700);
                    }
                    if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), 0) } != 0 {
                        let retry = std::io::Error::last_os_error();
                        if retry.kind() != std::io::ErrorKind::NotFound {
                            return Err(retry);
                        }
                    }
                } else if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

/// Remove the directory at `path` via `rmdir` only if `lstat(path)` still
/// matches `(dev, ino)`. If `path` was moved or replaced, leaves any
/// replacement completely untouched.
pub(super) fn rmdir_if_same_inode(path: &Path, dev: u64, ino: u64) {
    if path_matches_dir_identity(path, dev, ino) {
        let _ = std::fs::remove_dir(path);
    }
}

/// Remove a verified Git worktree admin directory relative to `<common>/worktrees`
/// using an already-opened and verified `admin_fd`, unlinking `HEAD.lock` last
/// so Git cannot mutate `HEAD` while the directory is being torn down.
pub(super) fn remove_verified_admin_dir(
    common_dir: &Path,
    admin: &Path,
    admin_fd: std::os::fd::OwnedFd,
) -> Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let admin_name = admin
        .file_name()
        .context("parallel scratch admin dir has no name")?;
    let worktrees_dir = common_dir.join("worktrees");
    let worktrees_fd = open_dir_nofollow(&worktrees_dir)
        .with_context(|| format!("cannot open {}", worktrees_dir.display()))?;
    unlink_at_ignore_not_found(admin_fd.as_raw_fd(), "HEAD")
        .with_context(|| format!("cannot unlink {}/HEAD", admin.display()))?;
    remove_dir_contents_at(admin_fd.as_raw_fd(), Some(b"HEAD.lock"))
        .with_context(|| format!("cannot clear {}", admin.display()))?;
    unlink_at_ignore_not_found(admin_fd.as_raw_fd(), "HEAD.lock")
        .with_context(|| format!("cannot unlink {}/HEAD.lock", admin.display()))?;
    drop(admin_fd);
    let c_name = CString::new(admin_name.as_bytes())
        .map_err(|e| anyhow::anyhow!("invalid admin dir name: {e}"))?;
    // SAFETY: `worktrees_fd` is open and `c_name` is a NUL-terminated basename.
    if unsafe {
        libc::unlinkat(
            worktrees_fd.as_raw_fd(),
            c_name.as_ptr(),
            libc::AT_REMOVEDIR,
        )
    } != 0
    {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(err).with_context(|| format!("cannot remove {}", admin.display()));
        }
    }
    Ok(())
}

pub(super) fn resolve_admin_from_dir_fd(
    dir_fd: std::os::fd::RawFd,
    worktree_path: &Path,
) -> Result<PathBuf> {
    let text = read_regular_file_at(dir_fd, ".git")
        .with_context(|| format!("cannot read {}/.git", worktree_path.display()))?;
    let rest = text
        .trim()
        .strip_prefix("gitdir:")
        .with_context(|| format!("{}/.git is not a gitdir link", worktree_path.display()))?;
    let target = resolve_git_link(worktree_path, Path::new(rest.trim()));
    std::fs::canonicalize(&target)
        .with_context(|| format!("cannot resolve worktree admin dir {}", target.display()))
}

pub(super) fn verify_admin_detached_and_gitdir(
    admin_fd: std::os::fd::RawFd,
    admin: &Path,
    expected_path: &Path,
) -> Result<bool> {
    let head = match read_regular_file_at(admin_fd, "HEAD") {
        Ok(head) => head,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !is_detached_oid(&head) {
        return Ok(false);
    }
    let gitdir = match read_regular_file_at(admin_fd, "gitdir") {
        Ok(gitdir) => gitdir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let recorded = resolve_git_link(admin, Path::new(gitdir.trim()));
    let expected = expected_path.join(".git");
    Ok(git_paths_match(&recorded, &expected))
}

pub(super) fn dot_git_points_to_admin(
    dir_fd: std::os::fd::RawFd,
    worktree_path: &Path,
    admin: &Path,
) -> Result<bool> {
    let text = match read_regular_file_at(dir_fd, ".git") {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let Some(rest) = text.trim().strip_prefix("gitdir:") else {
        return Ok(false);
    };
    let target = resolve_git_link(worktree_path, Path::new(rest.trim()));
    let canonical_target = match std::fs::canonicalize(&target) {
        Ok(path) => path,
        Err(_) => return Ok(false),
    };
    let canonical_admin = match std::fs::canonicalize(admin) {
        Ok(path) => path,
        Err(_) => return Ok(false),
    };
    Ok(canonical_target == canonical_admin)
}

pub(super) fn try_acquire_parallel_slot_lock(path: &Path) -> Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("cannot open parallel scratch lock {}", path.display()))?;
    if !file.metadata()?.file_type().is_file() {
        bail!(
            "parallel scratch lock {} is not a regular file",
            path.display()
        );
    }
    // SAFETY: `file` owns the open descriptor and keeps the flock until Drop.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(error)
            .with_context(|| format!("cannot lock parallel scratch {}", path.display()));
    }
    Ok(Some(file))
}

pub(super) enum ParallelScratchOwnership {
    /// Exclusively created empty directory pinned by `(dir_fd, dev, ino)`
    /// before `git worktree add --detach --no-checkout` runs. Drop only removes
    /// the empty directory via non-recursive `rmdir` on matching `(dev, ino)`
    /// and never touches populated checkouts or admin registrations.
    ReservedEmptyDir {
        dir_fd: std::os::fd::OwnedFd,
        dev: u64,
        ino: u64,
    },
    /// Proven detached parallel scratch worktree pinned by an open directory
    /// descriptor (`dir_fd`), inode identity `(dev, ino)`, and per-allocation
    /// ownership token in `<admin>/arc-parallel-scratch-owner`.
    OwnedWorktree {
        admin: PathBuf,
        dir_fd: std::os::fd::OwnedFd,
        dev: u64,
        ino: u64,
        token: String,
    },
}

/// An isolated detached checkout owned exclusively by one parallel gate run.
///
/// Each allocation exclusively creates and pins a fresh unique per-run
/// directory directly inside `<worktrees_dir>/.arc-parallel` before invoking
/// Git (avoiding path reuse, relocation, and post-add replacement adoption, so
/// relative Git worktree links work natively and crashed runs never strand
/// future invocations), while holding a per-slot flock strictly to key warm
/// default `path-stable` build storage. Cleanup acquires `<admin>/HEAD.lock`
/// before verifying detached state, severs `.git`/`gitdir`, and clears contents
/// strictly through the pinned `dir_fd`.
pub(super) struct ParallelScratchWorktree {
    pub(super) common_dir: PathBuf,
    pub(super) path: PathBuf,
    pub(super) storage_key: PathBuf,
    pub(super) ownership: ParallelScratchOwnership,
    pub(super) _lock: std::fs::File,
}

impl ParallelScratchWorktree {
    fn allocate(ctx: &Ctx, slug: &str, gate: &str, revision: &str) -> Result<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::DirBuilderExt;

        crate::interruption::check()?;
        let toplevel = gitio::toplevel(&ctx.cwd)?;
        let common_dir = std::fs::canonicalize(gitio::common_dir(&ctx.cwd)?)?;
        let repo_name = toplevel
            .file_name()
            .context("cannot determine repository name")?
            .to_string_lossy()
            .into_owned();
        let config = crate::config::load()?;
        let worktrees_root = if config.worktrees_dir.is_relative() {
            toplevel.join(config.worktrees_dir)
        } else {
            config.worktrees_dir
        };
        let scratch_root = worktrees_root.join(PARALLEL_SCRATCH_NAMESPACE);
        let lock_root = common_dir.join("arc").join("parallel-scratch");
        for dir in [common_dir.join("arc"), lock_root.clone()] {
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot create {}", dir.display()));
                }
            }
            if !std::fs::symlink_metadata(&dir)?.file_type().is_dir() {
                bail!("{} is not a real directory", dir.display());
            }
        }
        let base = parallel_scratch_base(&common_dir, &repo_name, slug, gate);
        for slot in 0..MAX_PARALLEL_SCRATCH_SLOTS {
            crate::interruption::check()?;
            let lock_path = lock_root.join(format!("{base}-{slot}.lock"));
            let Some(lock) = try_acquire_parallel_slot_lock(&lock_path)? else {
                continue;
            };
            let storage_key = normalize_scratch_path(&scratch_root.join(format!("{base}-{slot}")));
            let token = ulid::Ulid::new().to_string();
            let path = normalize_scratch_path(&scratch_root.join(format!("{base}-{slot}-{token}")));
            if let Some(prefix) = ctx.excluded_by_sandbox(&path)? {
                bail!(
                    "{} lies outside the sandbox at {}",
                    path.display(),
                    prefix.display()
                );
            }
            let resolved = config::resolved(&path);
            if std::fs::symlink_metadata(&path).is_ok()
                || gitio::worktree_inventory(&ctx.cwd)?
                    .iter()
                    .any(|entry| entry.path == path || config::resolved(&entry.path) == resolved)
            {
                bail!(
                    "refusing to use occupied path {} without parallel-scratch ownership; \
                     move or remove it and retry",
                    path.display()
                );
            }
            let parent = path
                .parent()
                .context("parallel scratch path has no parent")?;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
            if !std::fs::symlink_metadata(parent)?.file_type().is_dir() {
                bail!("{} is not a real directory", parent.display());
            }
            crate::interruption::check()?;

            // Exclusively reserve and pin the empty target directory BEFORE
            // invoking Git so we never reopen the pathname to adopt a
            // same-commit detached replacement swapped in after Git returns.
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .with_context(|| format!("cannot reserve parallel scratch {}", path.display()))?;
            let reserved_fd = open_dir_nofollow(&path)
                .with_context(|| format!("cannot open reserved scratch {}", path.display()))?;
            let (dev, ino) = fstat_fd(reserved_fd.as_raw_fd())?;
            let mut guard = Self {
                common_dir: common_dir.clone(),
                path: path.clone(),
                storage_key,
                ownership: ParallelScratchOwnership::ReservedEmptyDir {
                    dir_fd: reserved_fd,
                    dev,
                    ino,
                },
                _lock: lock,
            };
            let path_display = path.display().to_string();
            let (add_status, add_stderr) = run_interruptible_git_status(
                &ctx.cwd,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    "--no-checkout",
                    &path_display,
                    revision,
                ],
            )?;
            if !add_status.success() {
                // Propagate interruption first if Git was stopped before
                // completing; `guard` stays in `ReservedEmptyDir`, so any
                // external checkout placed at `path` is left untouched.
                crate::interruption::check()?;
                bail!(
                    "git worktree add --detach --no-checkout {path_display} {revision} failed: {}",
                    add_stderr.trim()
                );
            }
            // Git completed `worktree add` into our pre-pinned directory. Claim
            // ownership BEFORE checking for a signal that arrived right after
            // Git registered the worktree, so Drop cleanly removes the
            // registration if we exit due to interruption.
            if !path_matches_dir_identity(&path, dev, ino) {
                bail!(
                    "refusing to claim parallel scratch {} because its reserved directory identity changed",
                    path.display()
                );
            }
            let reserved_raw_fd = match &guard.ownership {
                ParallelScratchOwnership::ReservedEmptyDir { dir_fd, .. } => dir_fd.as_raw_fd(),
                ParallelScratchOwnership::OwnedWorktree { .. } => unreachable!(),
            };
            let admin = resolve_admin_from_dir_fd(reserved_raw_fd, &path)?;
            let worktrees_admin = std::fs::canonicalize(common_dir.join("worktrees"))?;
            if !admin.starts_with(&worktrees_admin) {
                bail!(
                    "parallel scratch admin dir {} lies outside {}",
                    admin.display(),
                    worktrees_admin.display()
                );
            }
            let admin_fd = open_dir_nofollow(&admin)
                .with_context(|| format!("cannot open {}", admin.display()))?;
            if !verify_admin_detached_and_gitdir(admin_fd.as_raw_fd(), &admin, &path)? {
                bail!(
                    "refusing to claim worktree at {} because HEAD is not detached or gitdir does not match",
                    path.display()
                );
            }
            let head_ref = read_regular_file_at(admin_fd.as_raw_fd(), "HEAD")
                .with_context(|| format!("cannot read {}/HEAD", admin.display()))?;
            if head_ref.trim() != revision {
                bail!(
                    "refusing to claim worktree at {} because HEAD does not match {}",
                    path.display(),
                    revision
                );
            }
            drop(admin_fd);
            write_file_atomic_exclusive_in_dir(
                &admin,
                PARALLEL_SCRATCH_OWNER_FILE,
                parallel_scratch_owner_marker(&common_dir, &path, &token).as_bytes(),
            )?;
            let placeholder_fd = open_dir_nofollow(&common_dir)?;
            let owned_dir_fd = match std::mem::replace(
                &mut guard.ownership,
                ParallelScratchOwnership::ReservedEmptyDir {
                    dir_fd: placeholder_fd,
                    dev,
                    ino,
                },
            ) {
                ParallelScratchOwnership::ReservedEmptyDir { dir_fd, .. } => dir_fd,
                ParallelScratchOwnership::OwnedWorktree { .. } => unreachable!(),
            };
            let raw_dir_fd = owned_dir_fd.as_raw_fd();
            guard.ownership = ParallelScratchOwnership::OwnedWorktree {
                admin,
                dir_fd: owned_dir_fd,
                dev,
                ino,
                token,
            };
            crate::interruption::check()?;
            guard.verify_live_ownership(Some(revision))?;

            // Populate the working tree (including any post-checkout hook)
            // strictly inside the pinned `dir_fd` via `fchdir(2)` without
            // `--detach` or `--force`, so neither a swapped checkout at `path`
            // nor an in-place branch switch can lose edits or be detached.
            run_interruptible_git_at_fd(raw_dir_fd, &["checkout", "HEAD"])?;
            crate::interruption::check()?;
            guard.verify_live_ownership(Some(revision))?;
            return Ok(guard);
        }
        bail!(
            "all {MAX_PARALLEL_SCRATCH_SLOTS} parallel scratch slots for gate {gate:?} are in use"
        );
    }

    fn pinned_handle(&self) -> Result<(std::os::fd::RawFd, &Path)> {
        use std::os::fd::AsRawFd;

        match &self.ownership {
            ParallelScratchOwnership::OwnedWorktree { dir_fd, admin, .. } => {
                Ok((dir_fd.as_raw_fd(), admin.as_path()))
            }
            ParallelScratchOwnership::ReservedEmptyDir { .. } => {
                bail!("parallel scratch {} is not owned", self.path.display())
            }
        }
    }

    /// Confirm that `self.path` still resolves to the exact pinned directory
    /// inode, retains our ownership token, remains detached (at
    /// `expected_revision` when specified), and keeps mutually consistent
    /// `.git` and `admin/gitdir` links.
    pub(super) fn verify_live_ownership(&self, expected_revision: Option<&str>) -> Result<()> {
        use std::os::fd::AsRawFd;

        let ParallelScratchOwnership::OwnedWorktree {
            admin,
            dir_fd,
            dev,
            ino,
            token,
        } = &self.ownership
        else {
            bail!("parallel scratch {} is not owned", self.path.display());
        };
        if !path_matches_dir_identity(&self.path, *dev, *ino) {
            bail!(
                "refusing to use parallel scratch {} because its directory identity changed",
                self.path.display()
            );
        }
        let admin_fd = open_dir_nofollow(admin).with_context(|| {
            format!("cannot inspect parallel scratch admin {}", admin.display())
        })?;
        let marker = read_regular_file_at(admin_fd.as_raw_fd(), PARALLEL_SCRATCH_OWNER_FILE)
            .with_context(|| {
                format!(
                    "parallel scratch {} lost its ownership marker",
                    self.path.display()
                )
            })?;
        if marker != parallel_scratch_owner_marker(&self.common_dir, &self.path, token) {
            bail!(
                "refusing to use parallel scratch {} because its ownership marker changed",
                self.path.display()
            );
        }
        if !verify_admin_detached_and_gitdir(admin_fd.as_raw_fd(), admin, &self.path)? {
            bail!(
                "refusing to use parallel scratch {} because its detached state or gitdir binding changed",
                self.path.display()
            );
        }
        if let Some(expected_rev) = expected_revision {
            let head = read_regular_file_at(admin_fd.as_raw_fd(), "HEAD")
                .with_context(|| format!("cannot read {}/HEAD", admin.display()))?;
            if head.trim() != expected_rev {
                bail!(
                    "refusing to use parallel scratch {} because HEAD is no longer detached at {}",
                    self.path.display(),
                    expected_rev
                );
            }
        }
        if !dot_git_points_to_admin(dir_fd.as_raw_fd(), &self.path, admin)? {
            bail!(
                "refusing to use parallel scratch {} because its .git link no longer points to {}",
                self.path.display(),
                admin.display()
            );
        }
        Ok(())
    }
}

impl Drop for ParallelScratchWorktree {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        match &self.ownership {
            ParallelScratchOwnership::ReservedEmptyDir { dev, ino, .. } => {
                // Non-recursive `rmdir(2)` on matching `(dev, ino)` removes an
                // unused empty reservation while leaving any populated external
                // checkout or swapped path completely untouched.
                rmdir_if_same_inode(&self.path, *dev, *ino);
            }
            ParallelScratchOwnership::OwnedWorktree {
                admin,
                dir_fd,
                dev,
                ino,
                token,
            } => {
                let admin_fd = match open_dir_nofollow(admin) {
                    Ok(fd) => fd,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                    Err(error) => {
                        eprintln!(
                            "warning: cannot inspect parallel scratch admin {}: {error:#}",
                            admin.display()
                        );
                        return;
                    }
                };
                // Acquire Git's `<admin>/HEAD.lock` exclusively before checking
                // detached state so no concurrent `git switch -c` can repurpose
                // the checkout between check and deletion.
                let mut head_lock = match acquire_admin_head_lock(admin_fd.as_raw_fd()) {
                    Ok(lock) => lock,
                    Err(error) => {
                        eprintln!(
                            "warning: refusing to remove {} because parallel scratch HEAD lock could not be acquired ({error:#})",
                            self.path.display()
                        );
                        return;
                    }
                };
                let token_ok =
                    read_regular_file_at(admin_fd.as_raw_fd(), PARALLEL_SCRATCH_OWNER_FILE)
                        .map(|text| {
                            text == parallel_scratch_owner_marker(
                                &self.common_dir,
                                &self.path,
                                token,
                            )
                        })
                        .unwrap_or(false);
                let detached_and_bound =
                    verify_admin_detached_and_gitdir(admin_fd.as_raw_fd(), admin, &self.path)
                        .unwrap_or(false);
                let dot_git_ok =
                    dot_git_points_to_admin(dir_fd.as_raw_fd(), &self.path, admin).unwrap_or(false);
                let path_ok = path_matches_dir_identity(&self.path, *dev, *ino);
                if !token_ok || !detached_and_bound || !dot_git_ok || !path_ok {
                    eprintln!(
                        "warning: refusing to remove {} because parallel-scratch ownership or detached state changed",
                        self.path.display()
                    );
                    return;
                }
                // Sever Git worktree linkage while `HEAD.lock` is held and
                // before enumerating `dir_fd`, preventing any branch switch
                // from racing directory removal.
                let _ = unlink_at_ignore_not_found(dir_fd.as_raw_fd(), ".git");
                let _ = unlink_at_ignore_not_found(admin_fd.as_raw_fd(), "gitdir");
                // Remove contents strictly through the pinned `dir_fd` so a
                // replacement directory swapped in at `self.path` can never
                // be touched.
                if let Err(error) = remove_dir_contents_at(dir_fd.as_raw_fd(), None) {
                    eprintln!(
                        "warning: could not clear parallel scratch worktree {} ({error:#})",
                        self.path.display()
                    );
                }
                rmdir_if_same_inode(&self.path, *dev, *ino);
                head_lock.disarm();
                if let Err(error) = remove_verified_admin_dir(&self.common_dir, admin, admin_fd) {
                    eprintln!(
                        "warning: could not remove parallel scratch admin {} ({error:#})",
                        admin.display()
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn verify_all_parallel(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    slug: &str,
    required: Vec<(&String, &gates::Gate)>,
    total: usize,
    skipped_green: usize,
    run_id: &str,
    revision: &str,
    preparation_ms: u64,
    note: Option<String>,
    target_revision: Option<&str>,
    landing: Option<String>,
    mut collector: Option<&mut crate::verification_timing::VerificationStageCollector>,
    admission_role: crate::exclusive::Role,
) -> Result<i32> {
    if required.is_empty() {
        println!("gates: {skipped_green}/{total} pass");
        return Ok(if skipped_green == total { 0 } else { 1 });
    }
    if required.iter().any(|(_, gate)| gate.budget.is_some()) {
        store.adopt_budgets()?;
    }
    // Hold signal watch across the full scratch lifecycle. Declared before
    // `scratches` so Rust drops `scratches` first while signals stay watched,
    // ensuring every temporary detached worktree is removed before exiting.
    let _watch = crate::interruption::Watch::start().context("cannot watch for interruption")?;
    crate::interruption::check()?;
    let hostname = super::super::local_hostname();
    let mut scratches = Vec::with_capacity(required.len());
    for (name, _) in &required {
        scratches.push(ParallelScratchWorktree::allocate(
            ctx, slug, name, revision,
        )?);
    }
    // Group gates that resolve to the same path-stable build directory so
    // preparation and consumption stay under one continuous lease per gate
    // without contending on a shared external `prepare.directory`. Distinct
    // storage groups run concurrently.
    let mut storage_groups: Vec<Vec<usize>> = Vec::new();
    let mut group_by_dir: BTreeMap<PathBuf, usize> = BTreeMap::new();
    for (index, ((_, gate), scratch)) in required.iter().zip(&scratches).enumerate() {
        crate::interruption::check()?;
        scratch.verify_live_ownership(Some(revision))?;
        let (dir_fd, admin_path) = scratch.pinned_handle()?;
        let pinned = crate::warm_worktree::PinnedCheckout {
            dir_fd,
            admin: admin_path,
            common: &scratch.common_dir,
        };
        let resolved = {
            let _confinement = crate::confinement::Scope::new(&gate.confine);
            crate::warm_worktree::resolved_build_directory(
                &scratch.path,
                Some(&scratch.storage_key),
                Some(pinned),
            )?
        };
        match resolved {
            Some(dir) => {
                if let Some(&group_index) = group_by_dir.get(&dir) {
                    storage_groups[group_index].push(index);
                } else {
                    let group_index = storage_groups.len();
                    group_by_dir.insert(dir, group_index);
                    storage_groups.push(vec![index]);
                }
            }
            None => storage_groups.push(vec![index]),
        }
    }
    for (name, gate) in &required {
        eprintln!("running {name}: {}", gate.command);
    }
    let executed = thread::scope(|scope| {
        let handles = storage_groups
            .into_iter()
            .map(|indices| {
                let required = &required;
                let scratches = &scratches;
                let hostname = hostname.as_str();
                let note = note.as_deref();
                let landing = landing.as_deref();
                scope.spawn(
                    move || -> Result<Vec<(usize, CompletedVerification, bool, String)>> {
                        let mut group_results = Vec::with_capacity(indices.len());
                        for index in indices {
                            crate::interruption::check()?;
                            let (name, gate) = required[index];
                            let scratch = &scratches[index];
                            let scratch_path = scratch.path.as_path();
                            let (dir_fd, admin_path) = scratch.pinned_handle()?;
                            let pinned = crate::warm_worktree::PinnedCheckout {
                                dir_fd,
                                admin: admin_path,
                                common: &scratch.common_dir,
                            };
                            let verify_ownership = || scratch.verify_live_ownership(Some(revision));
                            verify_ownership()?;
                            let _confinement = crate::confinement::Scope::new(&gate.confine);
                            let preparing = Instant::now();
                            let prep_start = crate::verification_timing::monotonic_ns();
                            let prepared = crate::warm_worktree::prepare_isolated(
                                scratch_path,
                                Some(&scratch.storage_key),
                                Some(pinned),
                                Some(&verify_ownership),
                            )?;
                            let prep_end = crate::verification_timing::monotonic_ns();
                            let gate_preparation_ms = preparing.elapsed().as_millis() as u64
                                + if index == 0 { preparation_ms } else { 0 };
                            crate::interruption::check()?;
                            scratch.verify_live_ownership(Some(revision))?;
                            let environment_identity = match gate.environment.as_deref() {
                                Some(probe) => {
                                    let run = gates::environment_probe_with_prepared(
                                        scratch_path,
                                        probe,
                                        gate.timeout,
                                        Some(&prepared),
                                        Some(dir_fd),
                                    )?;
                                    if let Some(failure) = &run.failure {
                                        eprintln!(
                                        "warning: environment probe {probe:?} for gate {name:?} \
                                         yielded no identity: {}",
                                        failure.describe()
                                    );
                                    }
                                    run.identity
                                }
                                None => None,
                            };
                            crate::interruption::check()?;
                            scratch.verify_live_ownership(Some(revision))?;
                            let before = worktree_tree_at_fd(dir_fd, admin_path)?;
                            let dirt_before = dirt_at_fd(dir_fd)?;
                            let commit_tree = commit_tree_at_fd(dir_fd, revision)?;
                            let dirty_before = dirt_before.tracked
                                || dirt_before.untracked
                                || before != commit_tree;
                            let input = VerificationInput {
                                confine: gate.confine.clone(),
                                timings: gate.timings.clone(),
                                budget: Some(gate.declared_budget()),
                                exclusive: crate::exclusive::Request::for_gate(gate)
                                    .map(|request| request.with_role(admission_role)),
                                env: crate::gate_trailers::GateCommandEnv::for_gate(gate),
                                preparation_ms: gate_preparation_ms,
                                run_id: Some(run_id.to_owned()),
                                probe: None,
                                gate: Some(name.clone()),
                                command: gate.command.clone(),
                                timeout_seconds: gate.timeout,
                                work_declaration: Some(gates::declaration_identity(gate)),
                                declaration: gates::coverage_identity(gate),
                                attested_result: None,
                                tested_revision: None,
                                execution_host: None,
                                runner: None,
                                environment_identity,
                                note: note.map(str::to_owned),
                                falsification: None,
                                against_target: None,
                                target_revision: target_revision.map(str::to_owned),
                                landing: landing.map(str::to_owned),
                            };
                            let mut item = execute_verification(
                                input,
                                scratch_path,
                                revision.to_owned(),
                                hostname.to_owned(),
                                store.root.as_path(),
                                store.repository_id.as_str(),
                                change_id,
                                Some(&prepared),
                                Some(dir_fd),
                            )?;
                            drop(prepared);
                            scratch.verify_live_ownership(None)?;
                            let after = worktree_tree_at_fd(dir_fd, admin_path)?;
                            let post = head_at_fd(dir_fd)?;
                            let dirt_after = dirt_at_fd(dir_fd)?;
                            let head_moved = post != revision;
                            let tree_moved = after != before
                                || head_moved
                                || dirt_after.tracked
                                || dirt_after.untracked;
                            item.tested_tree = Some(before);
                            item.worktree_dirty = Some(dirty_before);
                            item.worktree_dirty_tracked = Some(dirt_before.tracked);
                            item.worktree_dirty_untracked = Some(dirt_before.untracked);
                            item.tree_moved = tree_moved;
                            item.parallel_batch = true;
                            if let Some((start, end)) =
                                prep_start.zip(prep_end).filter(|(s, e)| e >= s)
                            {
                                item.intervals.prepare = Some(match item.intervals.prepare {
                                    Some((old_s, old_e)) => (old_s.min(start), old_e.max(end)),
                                    None => (start, end),
                                });
                            }
                            group_results.push((index, item, head_moved, post));
                        }
                        Ok(group_results)
                    },
                )
            })
            .collect::<Vec<_>>();
        let mut completed = Vec::with_capacity(required.len());
        let mut first_error = None;
        for handle in handles {
            let outcome = handle
                .join()
                .map_err(|_| anyhow::anyhow!("gate worker panicked"))
                .and_then(|result| result);
            match outcome {
                Ok(entries) => completed.extend(entries),
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        first_error.map_or(Ok(completed), Err)
    });
    // Remove all temporary detached worktrees while the signal watch stays
    // active, before propagating any interruption or execution error.
    drop(scratches);
    crate::interruption::check()?;
    let mut executed = executed?;
    executed.sort_by_key(|(index, _, _, _)| *index);
    let post_head = gitio::fresh_read(|| gitio::head(&ctx.cwd))?;
    if post_head != revision {
        eprintln!(
            "warning: head moved during parallel verification ({revision} -> {post_head}); evidence recorded at {revision}"
        );
    }
    let mut completed = Vec::with_capacity(executed.len());
    let mut work_references = crate::gate_work::References::default();
    for (_, mut item, head_moved, post) in executed {
        if head_moved {
            eprintln!(
                "warning: head moved in {}'s isolated worktree during parallel verification ({revision} -> {post}); evidence recorded at {revision}",
                item.gate.as_deref().unwrap_or("command")
            );
        }
        if item.tree_moved {
            eprintln!(
                "warning: {}'s isolated worktree changed while the gate ran, so this evidence describes no single tree",
                item.gate.as_deref().unwrap_or("command")
            );
        }
        crate::gate_work::refuse_unattributed_batch(&mut item.timing);
        attach_work_reference(&mut work_references, store, &ctx.cwd, &mut item)?;
        if let Some(collector) = collector.as_deref_mut() {
            collector.add_executed(1);
            collector.record_gate_intervals(item.intervals);
        }
        completed.push(item);
    }
    let current_state = store.state(change_id)?;
    let current = ctx.declarations(&current_state)?;
    if current.gates.has_budgets() {
        store.adopt_budgets()?;
    }
    let ran_passed: usize = completed
        .iter_mut()
        .map(|item| {
            let judged = item
                .gate
                .as_ref()
                .and_then(|name| current.gates.gates.get(name))
                .map(|g| {
                    let mut judgement = g.destination_budget_judgement(
                        verification_execution_outcome(
                            item.probe.as_ref(),
                            item.result,
                            item.timed_out,
                        ),
                        crate::gate_budget::BudgetSurface::Integration,
                        &item.timing,
                    );
                    let _ = crate::gate_raise::fill_advice(
                        &ctx.cwd,
                        &current_state,
                        item.gate.as_deref().unwrap(),
                        &mut judgement,
                    );
                    judgement
                });
            item.display_budget = judged
                .map(Box::new)
                .or_else(|| item.timing.budget_at_run.clone());
            let budget = item.display_budget.as_deref();
            let subject = format!("gate {}", item.gate.as_deref().unwrap_or("command"));
            if let Some(reason) = budget.and_then(|b| b.reason(&item.timing, &item.hostname)) {
                println!("{subject}: {reason}");
            } else if let Some(warning) =
                budget.and_then(|b| crate::gate_budget::advisory_overrun_warning(&subject, b))
            {
                eprintln!("{warning}");
            }
            usize::from(
                item.result == VerifyResult::Pass
                    && !item.timed_out
                    && budget.is_none_or(|b| b.accepted()),
            )
        })
        .sum();
    append_verifications(ctx, store, change_id, completed)?;
    let passed = ran_passed + skipped_green;
    println!("gates: {passed}/{total} pass");
    Ok(if passed == total { 0 } else { 1 })
}
