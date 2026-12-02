//! The workspace feed. After each committed ledger or journal write, arc
//! appends one line to `<ai-home>/arc/feed/events.jsonl` naming what was
//! written. A follower such as `arc workspace watch` learns from it which
//! project to read again, without watching every ledger and journal
//! directory itself.
//!
//! A notice follows its write and never stands in for it. Failing to append
//! one fails nothing, and a follower that missed notices reads everything
//! again. Writers serialize opening the active file, appending, checking its
//! size, and rotating past `ROTATE_AT` bytes to `events.jsonl.1`, replacing the
//! previous one so the feed holds at most two files. Followers never create the
//! feed directory; when absent, they watch the nearest existing searchable
//! parent and attach once a writer creates it.

use anyhow::{Context, Result};
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) const SCHEMA: &str = "arc-workspace-feed/1";
pub(crate) const FILE: &str = "events.jsonl";
pub(crate) const PREVIOUS: &str = "events.jsonl.1";
const ROTATE_LOCK: &str = "rotate.lock";
const ROTATE_AT: u64 = 1 << 20;

/// Upper bound on waiting for the feed writer lock so a stalled lock never
/// blocks an already-committed ledger or journal command.
const LOCK_TIMEOUT: Duration = Duration::from_millis(500);
const LOCK_RETRY_MIN: Duration = Duration::from_millis(1);
const LOCK_RETRY_MAX: Duration = Duration::from_millis(10);

const DIR_EVENTS: u32 = libc::IN_ONLYDIR
    | libc::IN_MODIFY
    | libc::IN_CREATE
    | libc::IN_MOVED_TO
    | libc::IN_MOVED_FROM
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

/// Events on the deepest existing ancestor waiting for a missing child (or the
/// parent of a symlink component). Child events are filtered by the exact
/// expected child name so unrelated siblings stay quiet.
const ANCESTOR_CHILD_EVENTS: u32 = libc::IN_ONLYDIR
    | libc::IN_CREATE
    | libc::IN_MOVED_TO
    | libc::IN_MOVED_FROM
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

/// Events on an existing proper ancestor above the deepest watched directory
/// when its next component is a regular directory: wakes only if that ancestor
/// itself moves or is deleted.
const ANCESTOR_LINEAGE_EVENTS: u32 = libc::IN_ONLYDIR | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;

/// Upper bound on generation handoffs in one `Feed::lines` call so continuous
/// external rotation cannot spin a follower forever.
const MAX_HANDOFFS_PER_DRAIN: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviousIdentity {
    id: FileId,
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
}

fn file_id(file: &std::fs::File) -> Option<FileId> {
    file.metadata().ok().map(|metadata| FileId {
        dev: metadata.dev(),
        ino: metadata.ino(),
    })
}

fn stat_id(path: &Path) -> Option<FileId> {
    std::fs::metadata(path).ok().map(|metadata| FileId {
        dev: metadata.dev(),
        ino: metadata.ino(),
    })
}

fn stat_previous(path: &Path) -> Option<PreviousIdentity> {
    std::fs::metadata(path)
        .ok()
        .map(|metadata| PreviousIdentity {
            id: FileId {
                dev: metadata.dev(),
                ino: metadata.ino(),
            },
            len: metadata.len(),
            mtime: metadata.mtime(),
            mtime_nsec: metadata.mtime_nsec(),
        })
}

fn add_inotify_watch(inotify: RawFd, path: &Path, mask: u32) -> std::io::Result<libc::c_int> {
    let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| {
        std::io::Error::new(
            ErrorKind::InvalidInput,
            "the workspace feed's path holds a NUL byte",
        )
    })?;
    // SAFETY: `inotify` is owned by the caller and `cpath` is a valid NUL-terminated string.
    let wd = unsafe { libc::inotify_add_watch(inotify, cpath.as_ptr(), mask) };
    if wd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(wd)
    }
}

fn remove_inotify_watch(inotify: RawFd, wd: libc::c_int) {
    // SAFETY: `inotify` is owned by the caller; an already-removed `wd` returns EINVAL cleanly.
    unsafe {
        libc::inotify_rm_watch(inotify, wd);
    }
}

/// The feed's directory, or `None` when the AI home cannot be resolved. The
/// crate's own unit tests write ledgers in scratch directories under no
/// sandbox, so they have no feed: their notices would land in the
/// operator's.
pub(crate) fn dir() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        crate::config::ai_home()
            .ok()
            .map(|home| home.join("arc").join("feed"))
    })
    .clone()
}

/// A ledger file was published at `path`. The notice names the change
/// when the file belongs to one.
pub(crate) fn ledger_written(path: &Path) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut notice = serde_json::json!({
        "schema": SCHEMA,
        "at": now(),
        "source": "ledger",
        "path": path,
    });
    if let Some(change) = change_of(&path) {
        notice["change"] = change.into();
    }
    append(&notice);
}

/// A journal transaction committed in `dir`.
pub(crate) fn journal_written(dir: &Path) {
    append(&journal_notice(dir));
}

/// A binding was written to the journal in `dir`, which changes what the
/// registry says of it: the notice carries `binding`.
pub(crate) fn binding_written(dir: &Path) {
    let mut notice = journal_notice(dir);
    notice["binding"] = true.into();
    append(&notice);
}

fn journal_notice(dir: &Path) -> serde_json::Value {
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    serde_json::json!({
        "schema": SCHEMA,
        "at": now(),
        "source": "journal",
        "dir": dir,
    })
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// The change whose event a ledger path is: `changes/<change>/events/<file>`,
/// read from the end so that no directory above the ledger can match.
fn change_of(path: &Path) -> Option<String> {
    let parts: Vec<&std::ffi::OsStr> = path.iter().collect();
    match parts.as_slice() {
        [.., changes, change, events, _] if *changes == "changes" && *events == "events" => {
            change.to_str().map(str::to_string)
        }
        _ => None,
    }
}

/// Acquire the exclusive writer lock for `dir` within `timeout`, creating `dir`
/// on demand and retrying if the lock file was replaced while waiting. Returns
/// `(lock, waited)` where `waited` reports whether contention delayed this call
/// so callers keep ancillary cache cleanup outside the critical section.
fn lock_feed_dir_with(
    dir: &Path,
    timeout: Duration,
    is_interrupted: impl Fn() -> bool,
) -> (Option<std::fs::File>, bool) {
    let lock_path = dir.join(ROTATE_LOCK);
    let deadline = Instant::now() + timeout;
    let mut waited = false;
    for _ in 0..3 {
        if is_interrupted() {
            return (None, waited);
        }
        let open_lock = || {
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
        };
        let lock = open_lock().or_else(|_| {
            std::fs::create_dir_all(dir)?;
            open_lock()
        });
        let Ok(lock) = lock else {
            return (None, waited);
        };
        let mut retry = LOCK_RETRY_MIN;
        loop {
            if is_interrupted() {
                return (None, waited);
            }
            // SAFETY: `flock` reads only the descriptor, which `lock` keeps open;
            // the lock is released when `lock` closes.
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            let kind = std::io::Error::last_os_error().kind();
            if kind == ErrorKind::Interrupted {
                continue;
            }
            if kind != ErrorKind::WouldBlock {
                return (None, waited);
            }
            waited = true;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return (None, waited);
            }
            std::thread::sleep(retry.min(remaining));
            retry = (retry * 2).min(LOCK_RETRY_MAX);
        }
        let locked_id = file_id(&lock);
        let live_id = stat_id(&lock_path);
        if locked_id.is_some() && locked_id == live_id {
            return (Some(lock), waited);
        }
        if Instant::now() >= deadline {
            return (None, waited);
        }
    }
    (None, waited)
}

/// Append one notice as a single write under the feed writer lock, then rotate
/// when the file has grown past its bound.
fn append(notice: &serde_json::Value) {
    let Some(dir) = dir() else {
        return;
    };
    let mut line = notice.to_string();
    line.push('\n');
    let _ = append_line_at(
        &dir,
        line.as_bytes(),
        ROTATE_AT,
        LOCK_TIMEOUT,
        || crate::interruption::check().is_err(),
        || {},
    );
}

/// Serialized feed writer critical section: acquire `rotate.lock` within
/// `lock_timeout`, open the active file, append `line`, check its length
/// against `rotate_at`, and move it to `events.jsonl.1` before releasing the
/// lock. Once renamed away from `events.jsonl`, no writer holds a descriptor
/// for that generation. Any ancillary cache cleanup runs outside the lock.
fn append_line_at(
    dir: &Path,
    line: &[u8],
    rotate_at: u64,
    lock_timeout: Duration,
    is_interrupted: impl Fn() -> bool,
    after_open: impl FnOnce(),
) -> bool {
    let (lock, waited) = lock_feed_dir_with(dir, lock_timeout, is_interrupted);
    let written = if let Some(lock) = lock {
        let current = dir.join(FILE);
        let written = if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&current)
        {
            after_open();
            if file.write_all(line).is_ok() {
                if file
                    .metadata()
                    .is_ok_and(|metadata| metadata.len() > rotate_at)
                {
                    let _ = std::fs::rename(&current, dir.join(PREVIOUS));
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        drop(lock);
        written
    } else {
        false
    };
    if waited {
        crate::gitio::forget_answers();
    }
    written
}

struct WatchEntry {
    wd: libc::c_int,
    path: PathBuf,
    id: FileId,
    is_dir: bool,
    /// When watching an ancestor for a missing child or symlink replacement,
    /// the exact child entry name we care about.
    expected_child: Option<OsString>,
    /// True when `expected_child` is an existing symlink rather than a missing
    /// directory, so any change to that name invalidates the path lineage.
    child_is_symlink: bool,
}

fn inotify_event_name(bytes: &[u8]) -> Option<&OsStr> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    if end == 0 {
        return None;
    }
    Some(OsStr::from_bytes(&bytes[..end]))
}

/// The feed file, followed from where the watch started across rotation,
/// deferred directory creation, and ancestor lineage moves.
pub(crate) struct Feed {
    dir: PathBuf,
    inotify: OwnedFd,
    watches: Vec<WatchEntry>,
    /// The feed file being read together with its opened `(dev, ino)` identity,
    /// or `None` when no active generation is currently held.
    file: Option<(std::fs::File, FileId)>,
    /// Identity of `events.jsonl.1` already accounted for by startup, handoff,
    /// or a prior loss signal.
    known_previous: Option<PreviousIdentity>,
    /// The start of a line whose end has not been read yet.
    carry: Vec<u8>,
    lost: bool,
}

impl Feed {
    pub(crate) fn fd(&self) -> RawFd {
        self.inotify.as_raw_fd()
    }

    fn watching_dir(&self) -> bool {
        self.watches.iter().any(|entry| entry.is_dir)
    }

    fn watched_dir_id(&self) -> Option<FileId> {
        self.watches
            .iter()
            .find(|entry| entry.is_dir)
            .map(|entry| entry.id)
    }

    fn mark_lineage_lost(&mut self) {
        self.lost = true;
        self.file = None;
        self.carry.clear();
        self.known_previous = None;
    }

    /// Sleep on this feed alone, bounded by a deadline even across signals.
    pub(crate) fn wait(&self, deadline: Instant) -> Result<()> {
        loop {
            crate::interruption::check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            let mut fd = libc::pollfd {
                fd: self.fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let timeout =
                libc::c_int::try_from(remaining.as_millis().max(1)).unwrap_or(libc::c_int::MAX);
            // SAFETY: `fd` is valid for the call and the feed owns its descriptor.
            let count = unsafe { libc::poll(&mut fd, 1, timeout) };
            crate::interruption::check()?;
            if count >= 0 {
                anyhow::ensure!(
                    fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) == 0,
                    "the workspace feed descriptor closed"
                );
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error).context("cannot wait on the workspace feed");
            }
        }
    }

    pub(crate) fn open() -> Result<Feed> {
        let dir = crate::feed::dir()
            .context("the AI home cannot be resolved, so there is no workspace feed to follow")?;
        Self::open_in(dir)
    }

    /// Open a read-only follower for `dir`. If `dir` does not yet exist, attach
    /// to its nearest existing searchable ancestor without creating any path.
    fn open_in(dir: PathBuf) -> Result<Feed> {
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        // SAFETY: `inotify_init1` takes flags only and returns a new descriptor.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("cannot start inotify");
        }
        // SAFETY: `fd` is a descriptor this process just opened and owns.
        let inotify = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut feed = Feed {
            dir,
            inotify,
            watches: Vec::new(),
            file: None,
            known_previous: None,
            carry: Vec::new(),
            lost: false,
        };
        feed.attach_watch(false)?;
        if feed.watching_dir() {
            match std::fs::File::open(feed.dir.join(FILE)) {
                Ok(mut file) => {
                    if let Some(id) = file_id(&file) {
                        file.seek(std::io::SeekFrom::End(0))?;
                        feed.file = Some((file, id));
                    } else {
                        feed.lost = true;
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(_) => {
                    feed.lost = true;
                }
            }
            feed.known_previous = stat_previous(&feed.dir.join(PREVIOUS));
        }
        Ok(feed)
    }

    /// Attach inotify to `self.dir` (or its nearest existing searchable
    /// ancestor when absent) together with every readable ancestor along the
    /// path, verifying each watched identity after attachment so moves or
    /// creations racing with attachment cannot silently detach the follower.
    fn attach_watch(&mut self, allow_non_dir_fallback: bool) -> Result<()> {
        struct ExistingComponent<'a> {
            path: &'a Path,
            id: FileId,
            is_symlink: bool,
        }

        let dir = self.dir.clone();
        let mut chain: Vec<&Path> = dir
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        chain.reverse();

        let mut lineage_raced = false;
        for _ in 0..16 {
            let mut existing: Vec<ExistingComponent<'_>> = Vec::with_capacity(chain.len());
            let mut missing_child: Option<&Path> = None;
            let mut blocked_non_dir = false;

            for &component in &chain {
                match std::fs::symlink_metadata(component) {
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        missing_child = Some(component);
                        break;
                    }
                    Err(error)
                        if allow_non_dir_fallback
                            && error.raw_os_error() == Some(libc::ENOTDIR) =>
                    {
                        self.mark_lineage_lost();
                        missing_child = Some(component);
                        blocked_non_dir = true;
                        break;
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("cannot watch {}", component.display()));
                    }
                    Ok(lmeta) => {
                        let is_symlink = lmeta.file_type().is_symlink();
                        let meta = if is_symlink {
                            match std::fs::metadata(component) {
                                Ok(meta) => meta,
                                Err(error) if error.kind() == ErrorKind::NotFound => {
                                    if allow_non_dir_fallback {
                                        self.mark_lineage_lost();
                                        missing_child = Some(component);
                                        blocked_non_dir = true;
                                        break;
                                    }
                                    anyhow::bail!(
                                        "cannot watch {}: dangling symlink",
                                        component.display()
                                    );
                                }
                                Err(error)
                                    if allow_non_dir_fallback
                                        && error.raw_os_error() == Some(libc::ENOTDIR) =>
                                {
                                    self.mark_lineage_lost();
                                    missing_child = Some(component);
                                    blocked_non_dir = true;
                                    break;
                                }
                                Err(error) => {
                                    return Err(error).with_context(|| {
                                        format!("cannot watch {}", component.display())
                                    });
                                }
                            }
                        } else {
                            lmeta
                        };
                        if !meta.is_dir() {
                            if allow_non_dir_fallback {
                                self.mark_lineage_lost();
                                missing_child = Some(component);
                                blocked_non_dir = true;
                                break;
                            }
                            anyhow::bail!("cannot watch {}: not a directory", component.display());
                        }
                        existing.push(ExistingComponent {
                            path: component,
                            id: FileId {
                                dev: meta.dev(),
                                ino: meta.ino(),
                            },
                            is_symlink,
                        });
                    }
                }
            }

            if existing.is_empty() {
                anyhow::bail!(
                    "cannot watch {}: no existing parent directory",
                    self.dir.display()
                );
            }

            let deepest = existing.len() - 1;
            let watching_dir = existing[deepest].path == self.dir;
            let mut new_watches: Vec<WatchEntry> = Vec::with_capacity(existing.len());
            let mut raced = false;

            let cleanup_temporary =
                |inotify: RawFd, existing_watches: &[WatchEntry], temp: &[WatchEntry]| {
                    for entry in temp {
                        if !existing_watches.iter().any(|old| old.wd == entry.wd) {
                            remove_inotify_watch(inotify, entry.wd);
                        }
                    }
                };

            for i in 0..=deepest {
                let is_deepest = i == deepest;
                let (mask, expected_child, child_is_symlink) = if is_deepest {
                    if watching_dir {
                        (DIR_EVENTS, None, false)
                    } else {
                        let child_name = missing_child
                            .and_then(|child| child.file_name().map(OsStr::to_os_string));
                        (ANCESTOR_CHILD_EVENTS, child_name, false)
                    }
                } else if existing[i + 1].is_symlink {
                    let child_name = existing[i + 1].path.file_name().map(OsStr::to_os_string);
                    (ANCESTOR_CHILD_EVENTS, child_name, true)
                } else if existing[i].path.parent().is_none() {
                    continue;
                } else {
                    (ANCESTOR_LINEAGE_EVENTS, None, false)
                };

                let effective_mask = if new_watches.iter().any(|entry| entry.id == existing[i].id) {
                    mask | libc::IN_MASK_ADD
                } else {
                    mask
                };

                match add_inotify_watch(self.inotify.as_raw_fd(), existing[i].path, effective_mask)
                {
                    Ok(wd) => {
                        if let Some(existing_entry) =
                            new_watches.iter_mut().find(|entry| entry.wd == wd)
                        {
                            if is_deepest {
                                existing_entry.path = existing[i].path.to_path_buf();
                                existing_entry.is_dir = watching_dir;
                                existing_entry.expected_child = expected_child;
                                existing_entry.child_is_symlink = child_is_symlink;
                            }
                        } else {
                            new_watches.push(WatchEntry {
                                wd,
                                path: existing[i].path.to_path_buf(),
                                id: existing[i].id,
                                is_dir: is_deepest && watching_dir,
                                expected_child,
                                child_is_symlink,
                            });
                        }
                    }
                    Err(error)
                        if error.kind() == ErrorKind::NotFound
                            || error.raw_os_error() == Some(libc::ENOTDIR) =>
                    {
                        raced = true;
                        break;
                    }
                    Err(error) if !is_deepest && error.kind() == ErrorKind::PermissionDenied => {
                        continue;
                    }
                    Err(error) => {
                        cleanup_temporary(self.inotify.as_raw_fd(), &self.watches, &new_watches);
                        return Err(error).with_context(|| {
                            format!("cannot watch {}", existing[i].path.display())
                        });
                    }
                }
            }

            if raced {
                cleanup_temporary(self.inotify.as_raw_fd(), &self.watches, &new_watches);
                lineage_raced = true;
                continue;
            }

            let identities_stable = existing.iter().all(|comp| {
                let Ok(live_lmeta) = std::fs::symlink_metadata(comp.path) else {
                    return false;
                };
                if live_lmeta.file_type().is_symlink() != comp.is_symlink {
                    return false;
                }
                stat_id(comp.path) == Some(comp.id)
            });
            if !identities_stable {
                cleanup_temporary(self.inotify.as_raw_fd(), &self.watches, &new_watches);
                lineage_raced = true;
                continue;
            }

            if !watching_dir && !blocked_non_dir {
                if let Some(child) = missing_child {
                    match std::fs::metadata(child) {
                        Err(error) if error.kind() == ErrorKind::NotFound => {}
                        Ok(metadata) if metadata.is_dir() => {
                            cleanup_temporary(
                                self.inotify.as_raw_fd(),
                                &self.watches,
                                &new_watches,
                            );
                            continue;
                        }
                        Ok(_) if allow_non_dir_fallback => {
                            self.mark_lineage_lost();
                        }
                        Ok(_) => {
                            cleanup_temporary(
                                self.inotify.as_raw_fd(),
                                &self.watches,
                                &new_watches,
                            );
                            anyhow::bail!("cannot watch {}: not a directory", child.display());
                        }
                        Err(error)
                            if allow_non_dir_fallback
                                && error.raw_os_error() == Some(libc::ENOTDIR) =>
                        {
                            self.mark_lineage_lost();
                        }
                        Err(error) => {
                            cleanup_temporary(
                                self.inotify.as_raw_fd(),
                                &self.watches,
                                &new_watches,
                            );
                            return Err(error)
                                .with_context(|| format!("cannot watch {}", child.display()));
                        }
                    }
                }
            }

            let replaced_or_removed = self.watches.iter().any(|old| {
                match existing.iter().find(|comp| comp.path == old.path) {
                    Some(comp) => comp.id != old.id,
                    None => true,
                }
            });
            if replaced_or_removed || (lineage_raced && !self.watches.is_empty()) {
                self.mark_lineage_lost();
            }

            for old in &self.watches {
                if !new_watches.iter().any(|new| new.wd == old.wd) {
                    remove_inotify_watch(self.inotify.as_raw_fd(), old.wd);
                }
            }
            self.watches = new_watches;
            return Ok(());
        }
        anyhow::bail!("cannot stabilize watch on {}", self.dir.display())
    }

    fn reattach_best_effort(&mut self) {
        if self.attach_watch(true).is_err() {
            self.mark_lineage_lost();
        }
    }

    /// Discard queued inotify events, advance or restore the directory watch
    /// chain when needed, and report whether an active watch woke on a
    /// relevant event.
    pub(crate) fn drain_wakeups(&mut self) -> bool {
        let mut buffer = [0u8; 4096];
        let mut woke = false;
        let mut reattach = false;
        loop {
            // SAFETY: the buffer is valid for its length; the descriptor is
            // non-blocking, so the loop ends when the queue is empty.
            let count = unsafe {
                libc::read(
                    self.inotify.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if count <= 0 {
                if count < 0
                    && !matches!(
                        std::io::Error::last_os_error().kind(),
                        ErrorKind::WouldBlock | ErrorKind::Interrupted
                    )
                {
                    self.mark_lineage_lost();
                    woke = true;
                }
                break;
            }
            let total = count as usize;
            let mut at = 0usize;
            while at + 16 <= total {
                let wd = i32::from_ne_bytes(buffer[at..at + 4].try_into().unwrap());
                let mask = u32::from_ne_bytes(buffer[at + 4..at + 8].try_into().unwrap());
                let len = u32::from_ne_bytes(buffer[at + 12..at + 16].try_into().unwrap()) as usize;
                let name_start = at + 16;
                let next = name_start.saturating_add(len).min(total);
                let name = inotify_event_name(&buffer[name_start..next]);
                at = next;

                if mask & libc::IN_Q_OVERFLOW != 0 {
                    self.mark_lineage_lost();
                    woke = true;
                    reattach = true;
                    continue;
                }
                let Some(idx) = self.watches.iter().position(|entry| entry.wd == wd) else {
                    continue;
                };
                let invalidated =
                    mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0;
                if invalidated {
                    let removed = self.watches.swap_remove(idx);
                    if mask & libc::IN_IGNORED == 0 {
                        remove_inotify_watch(self.inotify.as_raw_fd(), removed.wd);
                    }
                    self.mark_lineage_lost();
                    woke = true;
                    reattach = true;
                    continue;
                }
                let entry = &self.watches[idx];
                if entry.is_dir {
                    woke = true;
                } else {
                    let matches_child = match (name, entry.expected_child.as_deref()) {
                        (Some(event_name), Some(expected)) => event_name == expected,
                        (None, Some(_)) => true,
                        (_, None) => false,
                    };
                    if !matches_child {
                        continue;
                    }
                    woke = true;
                    reattach = true;
                    if entry.child_is_symlink
                        || (mask & (libc::IN_MOVED_FROM | libc::IN_DELETE) != 0)
                    {
                        self.mark_lineage_lost();
                    }
                }
            }
        }
        if reattach || self.watches.is_empty() {
            self.reattach_best_effort();
        }
        woke
    }

    /// Every whole line appended since the last call, and whether a line or
    /// generation could have been lost. When the active file rotates aside, the
    /// finalized old inode is drained to EOF before handing off, and generation
    /// identities are reconciled even when no active inode was held.
    pub(crate) fn lines(&mut self) -> (Vec<Vec<u8>>, bool) {
        self.lines_with_hook(|| {})
    }

    fn lines_with_hook(&mut self, mut after_initial_read: impl FnMut()) -> (Vec<Vec<u8>>, bool) {
        if let Some(watched_id) = self.watched_dir_id() {
            if stat_id(&self.dir) != Some(watched_id) {
                self.mark_lineage_lost();
                self.reattach_best_effort();
            }
        } else {
            self.reattach_best_effort();
        }
        let mut read = Vec::new();
        let mut lost = std::mem::take(&mut self.lost);
        if !self.watching_dir() {
            return (read, lost);
        }
        let path = self.dir.join(FILE);
        let previous_path = self.dir.join(PREVIOUS);
        let mut handoffs = 0usize;
        loop {
            if let Some((file, ours)) = self.file.as_mut() {
                let ours = *ours;
                lost |= drain_file(file, &mut self.carry);
                after_initial_read();
                let current = stat_id(&path);
                if current == Some(ours) {
                    take_complete_lines(&mut self.carry, &mut read);
                    break;
                }
                // Serialized writers never append to an inode after renaming it
                // away from `events.jsonl`, so draining once more captures every
                // finalized byte written before rotation.
                lost |= drain_file(file, &mut self.carry);
                take_complete_lines(&mut self.carry, &mut read);
                if !self.carry.is_empty() {
                    self.carry.clear();
                    lost = true;
                }
                self.file = None;
                let previous = stat_previous(&previous_path);
                if previous.map(|prev| prev.id) != Some(ours) {
                    lost = true;
                }
                self.known_previous = previous;
                handoffs += 1;
                if handoffs >= MAX_HANDOFFS_PER_DRAIN {
                    lost = true;
                    break;
                }
                continue;
            }

            // No active inode held: open `events.jsonl` first, then compare
            // `events.jsonl.1` against the last accounted-for generation so a
            // rotation racing before or during the open cannot go unseen.
            match std::fs::File::open(&path) {
                Ok(file) => {
                    let opened_id = file_id(&file);
                    let previous = stat_previous(&previous_path);
                    if previous != self.known_previous {
                        lost = true;
                        self.known_previous = previous;
                    }
                    let Some(id) = opened_id else {
                        lost = true;
                        break;
                    };
                    self.file = Some((file, id));
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    let previous = stat_previous(&previous_path);
                    if previous != self.known_previous {
                        lost = true;
                        self.known_previous = previous;
                    }
                    break;
                }
                Err(_) => {
                    lost = true;
                    break;
                }
            }
        }
        (read, lost)
    }
}

fn drain_file(file: &mut std::fs::File, carry: &mut Vec<u8>) -> bool {
    let mut lost = false;
    if file
        .stream_position()
        .ok()
        .zip(file.metadata().ok())
        .is_some_and(|(at, metadata)| at > metadata.len())
    {
        lost = true;
        carry.clear();
        let _ = file.rewind();
    }
    lost |= file.read_to_end(carry).is_err();
    lost
}

fn take_complete_lines(carry: &mut Vec<u8>, read: &mut Vec<Vec<u8>>) {
    let Some(end) = carry.iter().rposition(|byte| *byte == b'\n') else {
        return;
    };
    let rest = carry.split_off(end + 1);
    let complete = std::mem::replace(carry, rest);
    read.extend(
        complete
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(<[u8]>::to_vec),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    fn append_test_line(
        dir: &Path,
        line: &[u8],
        rotate_at: u64,
        after_open: impl FnOnce(),
    ) -> bool {
        append_line_at(dir, line, rotate_at, LOCK_TIMEOUT, || false, after_open)
    }

    fn wait_readable(feed: &Feed, timeout: Duration) -> bool {
        let mut pfd = libc::pollfd {
            fd: feed.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `pfd` is valid for the call and `feed` owns its descriptor.
        let count = unsafe { libc::poll(&mut pfd, 1, millis) };
        count > 0 && (pfd.revents & libc::POLLIN != 0)
    }

    #[test]
    fn a_change_file_names_its_change() {
        let root = Path::new("/work/changes/repo/.git/arc");
        assert_eq!(
            change_of(&root.join("changes/c-1/events/E1.json")).as_deref(),
            Some("c-1")
        );
        assert_eq!(change_of(&root.join("repository/events/E2.json")), None);
        assert_eq!(change_of(&root.join("provisional/c-1.json")), None);
    }

    /// Claim: writers serialize current-name open, append, length check, and
    /// rotation so a second publisher cannot rotate past a held open writer,
    /// and a follower retains every distinguishable notice across the rotation.
    #[test]
    fn writer_serialization_prevents_rotation_past_open_writer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let feed_dir = tmp.path().join("feed");
        std::fs::create_dir_all(&feed_dir).unwrap();
        let rotate_at = 64u64;
        assert!(append_test_line(&feed_dir, b"seed\n", rotate_at, || {}));
        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();

        let (opened_tx, opened_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (second_tx, second_rx) = mpsc::channel();

        let dir1 = feed_dir.clone();
        let first = std::thread::spawn(move || {
            assert!(append_test_line(
                &dir1,
                b"first-writer-notice\n",
                rotate_at,
                || {
                    opened_tx.send(()).unwrap();
                    release_rx
                        .recv_timeout(Duration::from_secs(5))
                        .expect("release first writer");
                },
            ));
        });
        opened_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first writer opened active feed");

        let dir2 = feed_dir.clone();
        let big = format!("{}\n", "B".repeat(128)).into_bytes();
        let big_expected = big[..big.len() - 1].to_vec();
        let second = std::thread::spawn(move || {
            assert!(append_test_line(&dir2, &big, rotate_at, || {
                second_tx.send(()).unwrap();
            }));
        });

        assert!(
            second_rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "second writer entered critical section while first held the active generation"
        );
        assert!(
            !feed_dir.join(PREVIOUS).exists(),
            "second writer rotated past the held writer"
        );

        release_tx.send(()).unwrap();
        first.join().unwrap();
        second.join().unwrap();
        assert!(
            feed_dir.join(PREVIOUS).is_file(),
            "second writer should have rotated once released"
        );

        assert!(append_test_line(
            &feed_dir,
            b"replacement-notice\n",
            rotate_at,
            || {},
        ));
        let (lines, lost) = feed.lines();
        assert!(!lost, "serialized single rotation should not report loss");
        assert_eq!(
            lines,
            vec![
                b"first-writer-notice".to_vec(),
                big_expected,
                b"replacement-notice".to_vec(),
            ]
        );
    }

    /// Claim: a stalled `rotate.lock` bounds writer contention so best-effort
    /// feed publication returns promptly without bypassing serialization or
    /// writing while the lock stays held.
    #[test]
    fn stalled_lock_bounds_wait_and_skips_notice() {
        let tmp = tempfile::TempDir::new().unwrap();
        let feed_dir = tmp.path().join("feed");
        std::fs::create_dir_all(&feed_dir).unwrap();
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(feed_dir.join(ROTATE_LOCK))
            .unwrap();
        // SAFETY: `lock_file` owns the descriptor until dropped.
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );

        let started = Instant::now();
        let wrote = append_line_at(
            &feed_dir,
            b"blocked-notice\n",
            ROTATE_AT,
            Duration::from_millis(120),
            || false,
            || {},
        );
        let elapsed = started.elapsed();
        assert!(!wrote, "must not write while rotate.lock is held");
        assert!(
            elapsed >= Duration::from_millis(100) && elapsed < Duration::from_secs(1),
            "unexpected stalled-lock wait duration: {elapsed:?}"
        );
        assert!(
            !feed_dir.join(FILE).exists(),
            "must not bypass lock to create or append events.jsonl"
        );
        drop(lock_file);
    }

    /// Claim: an active interruption aborts feed lock contention promptly
    /// without waiting for the full lock timeout.
    #[test]
    fn interrupted_lock_wait_returns_promptly() {
        let tmp = tempfile::TempDir::new().unwrap();
        let feed_dir = tmp.path().join("feed");
        std::fs::create_dir_all(&feed_dir).unwrap();
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(feed_dir.join(ROTATE_LOCK))
            .unwrap();
        // SAFETY: `lock_file` owns the descriptor until dropped.
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );

        let interrupted = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&interrupted);
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            trigger.store(true, Ordering::SeqCst);
        });

        let started = Instant::now();
        let wrote = append_line_at(
            &feed_dir,
            b"interrupted-notice\n",
            ROTATE_AT,
            Duration::from_secs(5),
            || interrupted.load(Ordering::SeqCst),
            || {},
        );
        let elapsed = started.elapsed();
        setter.join().unwrap();
        assert!(!wrote);
        assert!(
            elapsed < Duration::from_millis(500),
            "interrupted lock wait should return promptly, took {elapsed:?}"
        );
        drop(lock_file);
    }

    /// Claim: when a reader hits old EOF just before a writer appends a final
    /// tail and rotates, and a new current generation is already present at
    /// handoff, the reader drains the finalized old inode before switching so
    /// the tail notice is never silently dropped.
    #[test]
    fn reader_drains_finalized_tail_before_switching_to_replacement() {
        let tmp = tempfile::TempDir::new().unwrap();
        let feed_dir = tmp.path().join("feed");
        std::fs::create_dir_all(&feed_dir).unwrap();
        let rotate_at = 32u64;
        assert!(append_test_line(&feed_dir, b"initial\n", rotate_at, || {}));
        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();

        let tail = format!("tail-{}\n", "T".repeat(48)).into_bytes();
        let tail_expected = tail[..tail.len() - 1].to_vec();
        let mut fired = false;
        let (lines, lost) = feed.lines_with_hook(|| {
            if fired {
                return;
            }
            fired = true;
            // After the initial read hit old EOF, append a tail that rotates the
            // held inode and publish a replacement current file before handoff.
            assert!(append_test_line(&feed_dir, &tail, rotate_at, || {}));
            assert!(!feed_dir.join(FILE).exists(), "tail write should rotate");
            assert!(append_test_line(
                &feed_dir,
                b"replacement\n",
                rotate_at,
                || {},
            ));
            assert!(
                feed_dir.join(FILE).is_file(),
                "replacement should exist before handoff"
            );
        });

        assert!(fired);
        assert!(
            lost || lines.iter().any(|line| line == &tail_expected),
            "tail notice was neither drained nor reported as loss: lines={lines:?}, lost={lost}"
        );
        assert!(!lost, "provable single rotation should drain cleanly");
        assert_eq!(lines, vec![tail_expected, b"replacement".to_vec()]);
    }

    /// Claim: an unprovable multi-generation transition followed by a rename
    /// gap reports loss once, and subsequent empty reads without new rotations
    /// do not re-trigger loss.
    #[test]
    fn multiple_generation_transition_with_rename_gap_reports_loss_once() {
        let tmp = tempfile::TempDir::new().unwrap();
        let feed_dir = tmp.path().join("feed");
        std::fs::create_dir_all(&feed_dir).unwrap();
        let rotate_at = 16u64;
        assert!(append_test_line(&feed_dir, b"seed\n", rotate_at, || {}));
        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();

        // Generation 1 (held) rotates to .1, then generation 2 is created and
        // also rotates to .1, leaving `events.jsonl` absent (rename gap).
        assert!(append_test_line(
            &feed_dir,
            b"gen1-exceeds-threshold\n",
            rotate_at,
            || {},
        ));
        assert!(append_test_line(
            &feed_dir,
            b"gen2-exceeds-threshold\n",
            rotate_at,
            || {},
        ));
        assert!(!feed_dir.join(FILE).exists());
        assert!(feed_dir.join(PREVIOUS).is_file());

        let (lines, lost) = feed.lines();
        assert!(
            lost,
            "multi-generation rotation with rename gap must report loss"
        );
        assert_eq!(lines, vec![b"gen1-exceeds-threshold".to_vec()]);

        // Reconciled once: a quiet re-check must not report loss again.
        let (lines_again, lost_again) = feed.lines();
        assert!(!lost_again, "loss must be reconciled once per transition");
        assert!(lines_again.is_empty());

        // Still holding no inode: another generation rotates into .1 leaving a gap.
        assert!(append_test_line(
            &feed_dir,
            b"gen3-exceeds-threshold\n",
            rotate_at,
            || {},
        ));
        assert!(!feed_dir.join(FILE).exists());
        let (_, lost_third) = feed.lines();
        assert!(
            lost_third,
            "no-inode rotation into rename gap must report loss"
        );
        let (_, lost_third_again) = feed.lines();
        assert!(!lost_third_again);
    }

    /// Claim: opening a missing feed directory creates nothing, watches the
    /// nearest existing ancestor, ignores unrelated siblings, attaches once a
    /// writer creates both directory and file, and recovers after the observed
    /// feed directory is moved away and later recreated.
    #[test]
    fn read_only_open_watches_ancestor_and_recovers_invalidation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let feed_dir = tmp.path().join("ai/arc/feed");
        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();
        assert!(!tmp.path().join("ai").exists(), "open must create nothing");

        // Creating an unrelated sibling in the watched ancestor must not wake
        // as relevant, signal loss, or produce lines.
        std::fs::write(tmp.path().join("unrelated"), b"noop").unwrap();
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(
            !feed.drain_wakeups(),
            "unrelated sibling in watched ancestor must not report a relevant wakeup"
        );
        let (lines, lost) = feed.lines();
        assert!(!lost);
        assert!(lines.is_empty());

        // A writer creates the nested directories and publishes the first notice
        // before the follower wakes.
        assert!(append_test_line(
            &feed_dir,
            b"first-notice\n",
            ROTATE_AT,
            || {}
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups());
        let (lines, lost) = feed.lines();
        assert!(!lost);
        assert_eq!(lines, vec![b"first-notice".to_vec()]);

        // Removing the observed feed directory invalidates the watch and reports
        // loss once; recreating it via a writer reattaches cleanly.
        let moved = tmp.path().join("ai/arc/feed.old");
        std::fs::rename(&feed_dir, &moved).unwrap();
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups());
        let (_, lost_after_move) = feed.lines();
        assert!(
            lost_after_move,
            "moving the feed directory must report loss"
        );

        assert!(append_test_line(
            &feed_dir,
            b"after-recreate\n",
            ROTATE_AT,
            || {},
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups());
        let (lines, lost) = feed.lines();
        assert!(!lost);
        assert_eq!(lines, vec![b"after-recreate".to_vec()]);
    }

    /// Claim: moving and recreating an observed ancestor while the feed is
    /// initially absent reports loss (so notices written under the old ancestor
    /// are reconciled) and reattaches cleanly to the recreated feed.
    #[test]
    fn moving_observed_ancestor_while_feed_absent_reports_loss_and_reattaches() {
        let tmp = tempfile::TempDir::new().unwrap();
        let arc_dir = tmp.path().join("ai/arc");
        let feed_dir = arc_dir.join("feed");
        std::fs::create_dir_all(&arc_dir).unwrap();

        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();
        assert!(!feed_dir.exists());

        // Writer 1 creates feed and appends target notice before reader drains.
        assert!(append_test_line(
            &feed_dir,
            b"target-before-move\n",
            ROTATE_AT,
            || {},
        ));
        // Observed ancestor moves away; writer 2 recreates path with sibling notice.
        std::fs::rename(&arc_dir, tmp.path().join("ai/arc.moved")).unwrap();
        assert!(append_test_line(
            &feed_dir,
            b"sibling-after-move\n",
            ROTATE_AT,
            || {},
        ));

        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups());
        let (lines, lost) = feed.lines();
        assert!(
            lost,
            "moving an observed ancestor must report loss even if recreated"
        );
        assert_eq!(lines, vec![b"sibling-after-move".to_vec()]);

        // Reconciled once; subsequent writes arrive cleanly without loss.
        assert!(append_test_line(
            &feed_dir,
            b"steady-state\n",
            ROTATE_AT,
            || {},
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups());
        let (lines, lost) = feed.lines();
        assert!(!lost);
        assert_eq!(lines, vec![b"steady-state".to_vec()]);
    }

    /// Claim: when attached to an existing feed, unrelated files in ancestors
    /// above the feed keep the descriptor quiet, while moving and recreating a
    /// containing ancestor immediately wakes the follower, reports loss once,
    /// and reattaches to the new lineage.
    #[test]
    fn moving_containing_ancestor_of_attached_feed_wakes_and_reattaches() {
        let tmp = tempfile::TempDir::new().unwrap();
        let ai_dir = tmp.path().join("ai");
        let arc_dir = ai_dir.join("arc");
        let feed_dir = arc_dir.join("feed");
        assert!(append_test_line(&feed_dir, b"seed\n", ROTATE_AT, || {}));

        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();

        // Unrelated sibling files in ancestors above the attached feed must not
        // even wake the inotify descriptor.
        std::fs::write(arc_dir.join("unrelated-arc"), b"noop").unwrap();
        std::fs::write(ai_dir.join("unrelated-ai"), b"noop").unwrap();
        assert!(
            !wait_readable(&feed, Duration::from_millis(150)),
            "unrelated files in containing ancestors must not wake an attached feed"
        );

        // Moving the containing ancestor immediately wakes and reports loss.
        std::fs::rename(&arc_dir, ai_dir.join("arc.moved")).unwrap();
        assert!(
            wait_readable(&feed, Duration::from_secs(2)),
            "moving containing ancestor must wake attached feed"
        );
        assert!(feed.drain_wakeups());
        let (_, lost_after_move) = feed.lines();
        assert!(
            lost_after_move,
            "moving containing ancestor of attached feed must report loss"
        );

        // Recreating through a writer reattaches cleanly and delivers notices.
        assert!(append_test_line(
            &feed_dir,
            b"after-ancestor-recreate\n",
            ROTATE_AT,
            || {},
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups());
        let (lines, lost) = feed.lines();
        assert!(!lost);
        assert_eq!(lines, vec![b"after-ancestor-recreate".to_vec()]);
    }

    /// Claim: a non-directory at the feed path is refused at open rather than
    /// treated as a missing directory, preserving observer polling fallback.
    #[test]
    fn open_refuses_non_directory_feed_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let feed_path = tmp.path().join("feed");
        std::fs::write(&feed_path, b"not a directory").unwrap();
        assert!(
            Feed::open_in(feed_path).is_err(),
            "regular file at feed path must fail Feed::open_in"
        );
    }
}
