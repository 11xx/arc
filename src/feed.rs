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
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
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

/// Events on a symbolic link inode watched directly (without following it) when
/// its searchable parent directory cannot be watched: `IN_DELETE_SELF` and
/// `IN_MOVE_SELF` signal unlink, atomic replacement, and rename, while
/// `IN_ATTRIB` also catches link-count drops when a hard-linked symlink is
/// replaced.
const SYMLINK_EVENTS: u32 =
    libc::IN_DONT_FOLLOW | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ATTRIB;

/// Upper bound on generation handoffs in one `Feed::lines` call so continuous
/// external rotation cannot spin a follower forever.
const MAX_HANDOFFS_PER_DRAIN: usize = 64;

/// Maximum symbolic links expanded while resolving the feed path, matching
/// Linux's `MAXSYMLINKS` bound.
const MAX_SYMLINK_EXPANSIONS: usize = 40;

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

fn create_inotify_fd() -> Result<OwnedFd> {
    // SAFETY: `inotify_init1` takes flags only and returns a new descriptor.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("cannot start inotify");
    }
    // SAFETY: `fd` is a descriptor this process just opened and owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChildWatch {
    name: OsString,
    /// True for an existing symlink, unreadable child directory, or blocked
    /// non-directory entry so any change to that entry invalidates the resolved
    /// lineage.
    invalidates_lineage: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VerifiedSymlink {
    path: PathBuf,
    id: FileId,
    target: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchKind {
    FeedDir,
    Directory,
    Symlink,
}

impl WatchKind {
    fn is_dir(self) -> bool {
        matches!(self, WatchKind::FeedDir | WatchKind::Directory)
    }
}

struct WatchEntry {
    wd: libc::c_int,
    path: PathBuf,
    id: FileId,
    kind: WatchKind,
    mask: u32,
    /// Exact child entry names watched on this directory inode.
    children: Vec<ChildWatch>,
}

#[derive(Clone)]
struct WatchPlan {
    path: PathBuf,
    id: FileId,
    kind: WatchKind,
    mask: u32,
    children: Vec<ChildWatch>,
    /// True when EACCES on this inode has no fallback and must fail attachment.
    required: bool,
}

struct FallbackWatch {
    /// Primary plan inode whose `EACCES` activates this required fallback.
    when_denied: FileId,
    path: PathBuf,
    id: FileId,
    kind: WatchKind,
    mask: u32,
    child: Option<ChildWatch>,
}

enum TerminalCheck {
    Attached,
    Missing(PathBuf),
    BlockedNonDir { path: PathBuf, id: FileId },
    BrokenOther,
}

struct ResolvedPath {
    verified_dirs: Vec<(PathBuf, FileId)>,
    verified_symlinks: Vec<VerifiedSymlink>,
    plans: Vec<WatchPlan>,
    fallbacks: Vec<FallbackWatch>,
    terminal: TerminalCheck,
    lineage_broken: bool,
}

enum ResolveOutcome {
    Raced,
    Resolved(ResolvedPath),
}

enum PathStep {
    Root,
    Parent,
    Normal(OsString),
}

fn push_path_steps(path: &Path, out: &mut Vec<PathStep>) {
    for component in path.components() {
        match component {
            Component::RootDir => out.push(PathStep::Root),
            Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => out.push(PathStep::Parent),
            Component::Normal(name) => out.push(PathStep::Normal(name.to_os_string())),
        }
    }
}

fn merge_child(children: &mut Vec<ChildWatch>, child: ChildWatch) {
    if let Some(existing) = children.iter_mut().find(|c| c.name == child.name) {
        existing.invalidates_lineage |= child.invalidates_lineage;
    } else {
        children.push(child);
    }
}

fn upsert_plan(
    plans: &mut Vec<WatchPlan>,
    path: &Path,
    id: FileId,
    kind: WatchKind,
    mask: u32,
    child: Option<ChildWatch>,
    required: bool,
) -> bool {
    if let Some(plan) = plans.iter_mut().find(|plan| plan.id == id) {
        if plan.kind.is_dir() != kind.is_dir() {
            return false;
        }
        plan.mask |= mask;
        if kind == WatchKind::FeedDir {
            plan.kind = WatchKind::FeedDir;
            plan.path = path.to_path_buf();
        }
        plan.required |= required;
        if let Some(child) = child {
            merge_child(&mut plan.children, child);
        }
    } else {
        let mut children = Vec::new();
        if let Some(child) = child {
            children.push(child);
        }
        plans.push(WatchPlan {
            path: path.to_path_buf(),
            id,
            kind,
            mask,
            children,
            required,
        });
    }
    true
}

fn record_verified_dir(
    verified_dirs: &mut Vec<(PathBuf, FileId)>,
    path: &Path,
    id: FileId,
) -> bool {
    if let Some((_, existing_id)) = verified_dirs.iter().find(|(p, _)| p == path) {
        *existing_id == id
    } else {
        verified_dirs.push((path.to_path_buf(), id));
        true
    }
}

/// Walk `dir` component by component from `/`, expanding symlinks as Linux
/// path lookup does, and consolidate per-inode watch requirements plus
/// `EACCES` fallbacks covering both symlink entries and physical ancestors.
fn resolve_watch_path(dir: &Path, allow_non_dir_fallback: bool) -> Result<ResolveOutcome> {
    anyhow::ensure!(
        dir.is_absolute(),
        "cannot watch {}: path is not absolute",
        dir.display()
    );
    let root = PathBuf::from("/");
    let root_meta = std::fs::symlink_metadata(&root)
        .with_context(|| format!("cannot watch {}", root.display()))?;
    let root_id = FileId {
        dev: root_meta.dev(),
        ino: root_meta.ino(),
    };

    let mut cur_stack: Vec<(PathBuf, FileId)> = vec![(root.clone(), root_id)];
    let mut verified_dirs: Vec<(PathBuf, FileId)> = vec![(root, root_id)];
    let mut verified_symlinks: Vec<VerifiedSymlink> = Vec::new();
    let mut plans: Vec<WatchPlan> = Vec::new();
    let mut fallbacks: Vec<FallbackWatch> = Vec::new();

    let mut initial_steps = Vec::new();
    push_path_steps(dir, &mut initial_steps);
    let mut queue: VecDeque<PathStep> = initial_steps.into();
    let mut target_rem = 0usize;
    let mut symlink_expansions = 0usize;
    let mut terminal = TerminalCheck::Attached;
    let mut lineage_broken = false;

    while let Some(step) = queue.pop_front() {
        let in_target = target_rem > 0;
        target_rem = target_rem.saturating_sub(1);
        match step {
            PathStep::Root => {
                cur_stack.truncate(1);
            }
            PathStep::Parent => {
                if cur_stack.len() > 1 {
                    cur_stack.pop();
                }
            }
            PathStep::Normal(name) => {
                let (cur_path, cur_id) = cur_stack.last().unwrap().clone();
                let next_path = cur_path.join(&name);
                match std::fs::symlink_metadata(&next_path) {
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        if !upsert_plan(
                            &mut plans,
                            &cur_path,
                            cur_id,
                            WatchKind::Directory,
                            ANCESTOR_CHILD_EVENTS,
                            Some(ChildWatch {
                                name,
                                invalidates_lineage: false,
                            }),
                            true,
                        ) {
                            return Ok(ResolveOutcome::Raced);
                        }
                        terminal = TerminalCheck::Missing(next_path);
                        lineage_broken = in_target;
                        break;
                    }
                    Err(error)
                        if allow_non_dir_fallback
                            && error.raw_os_error() == Some(libc::ENOTDIR) =>
                    {
                        if !upsert_plan(
                            &mut plans,
                            &cur_path,
                            cur_id,
                            WatchKind::Directory,
                            ANCESTOR_CHILD_EVENTS,
                            Some(ChildWatch {
                                name,
                                invalidates_lineage: true,
                            }),
                            true,
                        ) {
                            return Ok(ResolveOutcome::Raced);
                        }
                        terminal = TerminalCheck::BrokenOther;
                        lineage_broken = true;
                        break;
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("cannot watch {}", next_path.display()));
                    }
                    Ok(lmeta) if lmeta.file_type().is_symlink() => {
                        let lstat_id = FileId {
                            dev: lmeta.dev(),
                            ino: lmeta.ino(),
                        };
                        symlink_expansions += 1;
                        let loop_exceeded = symlink_expansions > MAX_SYMLINK_EXPANSIONS;
                        if loop_exceeded && !allow_non_dir_fallback {
                            anyhow::bail!(
                                "cannot watch {}: too many levels of symbolic links",
                                next_path.display()
                            );
                        }
                        if !upsert_plan(
                            &mut plans,
                            &cur_path,
                            cur_id,
                            WatchKind::Directory,
                            ANCESTOR_CHILD_EVENTS,
                            Some(ChildWatch {
                                name,
                                invalidates_lineage: true,
                            }),
                            false,
                        ) {
                            return Ok(ResolveOutcome::Raced);
                        }
                        fallbacks.push(FallbackWatch {
                            when_denied: cur_id,
                            path: next_path.clone(),
                            id: lstat_id,
                            kind: WatchKind::Symlink,
                            mask: SYMLINK_EVENTS,
                            child: None,
                        });
                        let target = match std::fs::read_link(&next_path) {
                            Ok(target) => target,
                            Err(error)
                                if error.kind() == ErrorKind::NotFound
                                    || error.raw_os_error() == Some(libc::EINVAL) =>
                            {
                                return Ok(ResolveOutcome::Raced);
                            }
                            Err(error) => {
                                return Err(error).with_context(|| {
                                    format!("cannot watch {}", next_path.display())
                                });
                            }
                        };
                        let sym = VerifiedSymlink {
                            path: next_path,
                            id: lstat_id,
                            target: target.clone(),
                        };
                        if let Some(existing) = verified_symlinks
                            .iter()
                            .find(|entry| entry.path == sym.path)
                        {
                            if existing != &sym {
                                return Ok(ResolveOutcome::Raced);
                            }
                        } else {
                            verified_symlinks.push(sym);
                        }
                        if loop_exceeded {
                            terminal = TerminalCheck::BrokenOther;
                            lineage_broken = true;
                            break;
                        }
                        let mut target_steps = Vec::new();
                        push_path_steps(&target, &mut target_steps);
                        target_rem += target_steps.len();
                        for target_step in target_steps.into_iter().rev() {
                            queue.push_front(target_step);
                        }
                    }
                    Ok(lmeta) if lmeta.is_dir() => {
                        let id = FileId {
                            dev: lmeta.dev(),
                            ino: lmeta.ino(),
                        };
                        if !record_verified_dir(&mut verified_dirs, &next_path, id) {
                            return Ok(ResolveOutcome::Raced);
                        }
                        if !upsert_plan(
                            &mut plans,
                            &next_path,
                            id,
                            WatchKind::Directory,
                            ANCESTOR_LINEAGE_EVENTS,
                            None,
                            false,
                        ) {
                            return Ok(ResolveOutcome::Raced);
                        }
                        fallbacks.push(FallbackWatch {
                            when_denied: id,
                            path: cur_path,
                            id: cur_id,
                            kind: WatchKind::Directory,
                            mask: ANCESTOR_CHILD_EVENTS,
                            child: Some(ChildWatch {
                                name,
                                invalidates_lineage: true,
                            }),
                        });
                        cur_stack.push((next_path, id));
                    }
                    Ok(lmeta) => {
                        if !allow_non_dir_fallback {
                            anyhow::bail!("cannot watch {}: not a directory", next_path.display());
                        }
                        let id = FileId {
                            dev: lmeta.dev(),
                            ino: lmeta.ino(),
                        };
                        if !upsert_plan(
                            &mut plans,
                            &cur_path,
                            cur_id,
                            WatchKind::Directory,
                            ANCESTOR_CHILD_EVENTS,
                            Some(ChildWatch {
                                name,
                                invalidates_lineage: true,
                            }),
                            true,
                        ) {
                            return Ok(ResolveOutcome::Raced);
                        }
                        terminal = TerminalCheck::BlockedNonDir {
                            path: next_path,
                            id,
                        };
                        lineage_broken = true;
                        break;
                    }
                }
            }
        }
    }

    if matches!(terminal, TerminalCheck::Attached) {
        let (leaf_path, leaf_id) = cur_stack.last().unwrap();
        if !upsert_plan(
            &mut plans,
            leaf_path,
            *leaf_id,
            WatchKind::FeedDir,
            DIR_EVENTS,
            None,
            true,
        ) {
            return Ok(ResolveOutcome::Raced);
        }
    }

    Ok(ResolveOutcome::Resolved(ResolvedPath {
        verified_dirs,
        verified_symlinks,
        plans,
        fallbacks,
        terminal,
        lineage_broken,
    }))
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
/// deferred directory creation, and logical or physical ancestor moves.
pub(crate) struct Feed {
    dir: PathBuf,
    inotify: OwnedFd,
    watches: Vec<WatchEntry>,
    tracked_dirs: Vec<(PathBuf, FileId)>,
    tracked_symlinks: Vec<VerifiedSymlink>,
    /// True when the resolved path is blocked by a dangling symlink,
    /// non-directory, or symlink loop so a writer cannot initialize the feed.
    lineage_broken: bool,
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

/// Build a verified inotify descriptor and watch set covering `dir`. Any
/// `EACCES` on a non-required watch must activate and satisfy its fallback
/// coverage (parent child-watch for an unreadable directory, `IN_DONT_FOLLOW`
/// symlink-inode watch for a symlink inside an unreadable parent); unwatchable
/// coverage fails explicitly instead of skipping silently.
fn build_watch_set(
    dir: &Path,
    allow_non_dir_fallback: bool,
) -> Result<(OwnedFd, Vec<WatchEntry>, ResolvedPath, bool)> {
    let mut lineage_raced = false;
    for _ in 0..16 {
        let mut resolved = match resolve_watch_path(dir, allow_non_dir_fallback)? {
            ResolveOutcome::Raced => {
                lineage_raced = true;
                continue;
            }
            ResolveOutcome::Resolved(resolved) => resolved,
        };

        let new_inotify = create_inotify_fd()?;
        let mut active_plans: Vec<WatchPlan> = std::mem::take(&mut resolved.plans);
        let mut new_watches: Vec<WatchEntry> = Vec::with_capacity(active_plans.len());
        let mut denied: Vec<FileId> = Vec::new();
        let mut raced = false;
        let mut idx = 0usize;

        while idx < active_plans.len() {
            let plan = active_plans[idx].clone();
            idx += 1;

            if denied.contains(&plan.id) {
                if plan.required {
                    anyhow::bail!("cannot watch {}: Permission denied", plan.path.display());
                }
                continue;
            }

            match add_inotify_watch(new_inotify.as_raw_fd(), &plan.path, plan.mask) {
                Ok(wd) => {
                    if new_watches.iter().any(|entry| entry.wd == wd) {
                        raced = true;
                        break;
                    }
                    new_watches.push(WatchEntry {
                        wd,
                        path: plan.path,
                        id: plan.id,
                        kind: plan.kind,
                        mask: plan.mask,
                        children: plan.children,
                    });
                }
                Err(error)
                    if error.kind() == ErrorKind::NotFound
                        || error.raw_os_error() == Some(libc::ENOTDIR) =>
                {
                    raced = true;
                    break;
                }
                Err(error)
                    if plan.kind == WatchKind::Symlink
                        && error.kind() == ErrorKind::PermissionDenied
                        && std::fs::symlink_metadata(&plan.path).is_ok_and(|meta| {
                            !meta.file_type().is_symlink()
                                || FileId {
                                    dev: meta.dev(),
                                    ino: meta.ino(),
                                } != plan.id
                        }) =>
                {
                    raced = true;
                    break;
                }
                Err(error) if !plan.required && error.kind() == ErrorKind::PermissionDenied => {
                    denied.push(plan.id);
                    let fallbacks: Vec<&FallbackWatch> = resolved
                        .fallbacks
                        .iter()
                        .filter(|fb| fb.when_denied == plan.id)
                        .collect();
                    if fallbacks.is_empty() {
                        return Err(error)
                            .with_context(|| format!("cannot watch {}", plan.path.display()));
                    }
                    for fb in fallbacks {
                        if denied.contains(&fb.id) {
                            return Err(error)
                                .with_context(|| format!("cannot watch {}", plan.path.display()));
                        }
                        if let Some(existing) = new_watches.iter_mut().find(|w| w.id == fb.id) {
                            if existing.kind.is_dir() != fb.kind.is_dir() {
                                raced = true;
                                break;
                            }
                            let merged_mask = existing.mask | fb.mask;
                            if merged_mask != existing.mask {
                                match add_inotify_watch(
                                    new_inotify.as_raw_fd(),
                                    &existing.path,
                                    merged_mask,
                                ) {
                                    Ok(wd) if wd == existing.wd => {
                                        existing.mask = merged_mask;
                                    }
                                    Ok(_) => {
                                        raced = true;
                                        break;
                                    }
                                    Err(err)
                                        if err.kind() == ErrorKind::NotFound
                                            || err.raw_os_error() == Some(libc::ENOTDIR) =>
                                    {
                                        raced = true;
                                        break;
                                    }
                                    Err(err) => {
                                        return Err(err).with_context(|| {
                                            format!("cannot watch {}", existing.path.display())
                                        });
                                    }
                                }
                            }
                            if let Some(child) = &fb.child {
                                merge_child(&mut existing.children, child.clone());
                            }
                        } else if let Some(pending) =
                            active_plans[idx..].iter_mut().find(|p| p.id == fb.id)
                        {
                            if pending.kind.is_dir() != fb.kind.is_dir() {
                                raced = true;
                                break;
                            }
                            pending.mask |= fb.mask;
                            pending.required = true;
                            if let Some(child) = &fb.child {
                                merge_child(&mut pending.children, child.clone());
                            }
                        } else {
                            let mut children = Vec::new();
                            if let Some(child) = &fb.child {
                                children.push(child.clone());
                            }
                            active_plans.push(WatchPlan {
                                path: fb.path.clone(),
                                id: fb.id,
                                kind: fb.kind,
                                mask: fb.mask,
                                children,
                                required: true,
                            });
                        }
                    }
                    if raced {
                        break;
                    }
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("cannot watch {}", plan.path.display()));
                }
            }
        }

        if raced {
            lineage_raced = true;
            continue;
        }

        let dirs_stable = resolved.verified_dirs.iter().all(|(path, id)| {
            std::fs::symlink_metadata(path).is_ok_and(|meta| {
                !meta.file_type().is_symlink()
                    && meta.is_dir()
                    && FileId {
                        dev: meta.dev(),
                        ino: meta.ino(),
                    } == *id
            })
        });
        let symlinks_stable = resolved.verified_symlinks.iter().all(|sym| {
            std::fs::symlink_metadata(&sym.path).is_ok_and(|meta| {
                meta.file_type().is_symlink()
                    && FileId {
                        dev: meta.dev(),
                        ino: meta.ino(),
                    } == sym.id
            }) && std::fs::read_link(&sym.path).is_ok_and(|target| target == sym.target)
        });
        if !dirs_stable || !symlinks_stable {
            lineage_raced = true;
            continue;
        }

        match &resolved.terminal {
            TerminalCheck::Attached | TerminalCheck::BrokenOther => {}
            TerminalCheck::Missing(missing_path) => match std::fs::symlink_metadata(missing_path) {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Ok(_) => {
                    continue;
                }
                Err(error)
                    if allow_non_dir_fallback && error.raw_os_error() == Some(libc::ENOTDIR) =>
                {
                    lineage_raced = true;
                    continue;
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("cannot watch {}", missing_path.display()));
                }
            },
            TerminalCheck::BlockedNonDir { path, id } => {
                let still_blocked = std::fs::symlink_metadata(path).is_ok_and(|meta| {
                    !meta.file_type().is_symlink()
                        && !meta.is_dir()
                        && FileId {
                            dev: meta.dev(),
                            ino: meta.ino(),
                        } == *id
                });
                if !still_blocked {
                    lineage_raced = true;
                    continue;
                }
            }
        }

        anyhow::ensure!(
            !new_watches.is_empty(),
            "cannot establish watch coverage on {}",
            dir.display()
        );
        return Ok((new_inotify, new_watches, resolved, lineage_raced));
    }
    anyhow::bail!("cannot stabilize watch on {}", dir.display())
}

impl Feed {
    pub(crate) fn fd(&self) -> RawFd {
        self.inotify.as_raw_fd()
    }

    fn watching_dir(&self) -> bool {
        self.watches
            .iter()
            .any(|entry| entry.kind == WatchKind::FeedDir)
    }

    fn watched_dir_id(&self) -> Option<FileId> {
        self.watches
            .iter()
            .find(|entry| entry.kind == WatchKind::FeedDir)
            .map(|entry| entry.id)
    }

    fn mark_lineage_lost(&mut self) {
        self.lost = true;
        self.file = None;
        self.carry.clear();
        self.known_previous = None;
    }

    fn clear_watches(&mut self) {
        for entry in self.watches.drain(..) {
            remove_inotify_watch(self.inotify.as_raw_fd(), entry.wd);
        }
        self.tracked_dirs.clear();
        self.tracked_symlinks.clear();
        self.mark_lineage_lost();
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
        let (inotify, watches, resolved, _) = build_watch_set(&dir, false)?;
        let mut feed = Feed {
            dir,
            inotify,
            watches,
            tracked_dirs: resolved.verified_dirs,
            tracked_symlinks: resolved.verified_symlinks,
            lineage_broken: resolved.lineage_broken,
            file: None,
            known_previous: None,
            carry: Vec::new(),
            lost: false,
        };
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

    /// Rebuild verified inotify coverage for `self.dir` on a fresh inotify
    /// descriptor so removed watches leave no stale `IN_IGNORED` or queued
    /// events and raced attempts never mutate live watch masks.
    fn attach_watch(&mut self, allow_non_dir_fallback: bool) -> Result<()> {
        let (new_inotify, new_watches, resolved, lineage_raced) =
            build_watch_set(&self.dir, allow_non_dir_fallback)?;

        let had_watches = !self.watches.is_empty();
        let dir_replaced_or_removed = self.tracked_dirs.iter().any(|(old_path, old_id)| {
            match resolved
                .verified_dirs
                .iter()
                .find(|(path, _)| path == old_path)
            {
                Some((_, id)) => id != old_id,
                None => true,
            }
        });
        let symlink_changed = self
            .tracked_symlinks
            .iter()
            .any(|old| !resolved.verified_symlinks.contains(old));
        let broken_transition = had_watches && (self.lineage_broken != resolved.lineage_broken);
        if dir_replaced_or_removed
            || symlink_changed
            || broken_transition
            || (lineage_raced && had_watches)
        {
            self.mark_lineage_lost();
        }

        // Atomically replace the underlying inotify file description on the
        // existing descriptor number so `Feed::fd()` stays stable across
        // reattachments and external `/proc/<pid>/fdinfo` inspection never sees
        // the descriptor vanish.
        loop {
            // SAFETY: both descriptors are valid and distinct because
            // `new_inotify` was just opened while `self.inotify` remains open.
            if unsafe {
                libc::dup3(
                    new_inotify.as_raw_fd(),
                    self.inotify.as_raw_fd(),
                    libc::O_CLOEXEC,
                )
            } >= 0
            {
                break;
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error).context("cannot replace workspace feed descriptor");
            }
        }
        drop(new_inotify);

        self.watches = new_watches;
        self.tracked_dirs = resolved.verified_dirs;
        self.tracked_symlinks = resolved.verified_symlinks;
        self.lineage_broken = resolved.lineage_broken;
        Ok(())
    }

    fn reattach(&mut self) -> Result<()> {
        if let Err(error) = self.attach_watch(true) {
            self.clear_watches();
            return Err(error);
        }
        Ok(())
    }

    /// Discard queued inotify events, advance or restore the watch chain when
    /// needed, and report whether an active watch woke on a relevant event.
    /// Returns an error if required watch coverage cannot be reattached.
    pub(crate) fn drain_wakeups(&mut self) -> Result<bool> {
        let mut buffer = [0u8; 4096];
        let mut woke = false;
        let mut reattach = false;
        let mut stale_wds: Vec<libc::c_int> = Vec::new();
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
                if count < 0 {
                    let error = std::io::Error::last_os_error();
                    if !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) {
                        self.clear_watches();
                        return Err(error).context("cannot read workspace feed events");
                    }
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
                let invalidated = mask
                    & (libc::IN_IGNORED
                        | libc::IN_UNMOUNT
                        | libc::IN_DELETE_SELF
                        | libc::IN_MOVE_SELF)
                    != 0
                    || (self.watches[idx].kind == WatchKind::Symlink
                        && mask & libc::IN_ATTRIB != 0);
                if invalidated {
                    let removed = self.watches.swap_remove(idx);
                    if mask & libc::IN_IGNORED == 0 {
                        stale_wds.push(removed.wd);
                    }
                    self.mark_lineage_lost();
                    woke = true;
                    reattach = true;
                    continue;
                }
                let (is_feed_dir, matched_child, child_invalidates) = {
                    let entry = &self.watches[idx];
                    let (matched, invalidates) = if entry.children.is_empty() {
                        (false, false)
                    } else {
                        match name {
                            Some(event_name) => entry
                                .children
                                .iter()
                                .find(|child| child.name.as_os_str() == event_name)
                                .map_or((false, false), |child| (true, child.invalidates_lineage)),
                            None => (
                                true,
                                entry.children.iter().any(|child| child.invalidates_lineage),
                            ),
                        }
                    };
                    (entry.kind == WatchKind::FeedDir, matched, invalidates)
                };
                if is_feed_dir {
                    woke = true;
                }
                if matched_child {
                    woke = true;
                    reattach = true;
                    if child_invalidates || (mask & (libc::IN_MOVED_FROM | libc::IN_DELETE) != 0) {
                        self.mark_lineage_lost();
                    }
                }
            }
        }
        if reattach || self.watches.is_empty() {
            if let Err(error) = self.reattach() {
                for wd in stale_wds {
                    remove_inotify_watch(self.inotify.as_raw_fd(), wd);
                }
                return Err(error);
            }
        }
        Ok(woke || self.lost)
    }

    /// Every whole line appended since the last call, and whether a line or
    /// generation could have been lost. When the active file rotates aside, the
    /// finalized old inode is drained to EOF before handing off, and generation
    /// identities are reconciled even when no active inode was held.
    pub(crate) fn lines(&mut self) -> Result<(Vec<Vec<u8>>, bool)> {
        self.lines_with_hook(|| {})
    }

    fn lines_with_hook(
        &mut self,
        mut after_initial_read: impl FnMut(),
    ) -> Result<(Vec<Vec<u8>>, bool)> {
        if let Some(watched_id) = self.watched_dir_id() {
            if stat_id(&self.dir) != Some(watched_id) {
                self.mark_lineage_lost();
                self.reattach()?;
            }
        } else if self.watches.is_empty() || stat_id(&self.dir).is_some() {
            self.reattach()?;
        }
        let mut read = Vec::new();
        let mut lost = std::mem::take(&mut self.lost);
        if !self.watching_dir() {
            return Ok((read, lost));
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
        Ok((read, lost))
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
        let (lines, lost) = feed.lines().unwrap();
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
        let (lines, lost) = feed
            .lines_with_hook(|| {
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
            })
            .unwrap();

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

        let (lines, lost) = feed.lines().unwrap();
        assert!(
            lost,
            "multi-generation rotation with rename gap must report loss"
        );
        assert_eq!(lines, vec![b"gen1-exceeds-threshold".to_vec()]);

        // Reconciled once: a quiet re-check must not report loss again.
        let (lines_again, lost_again) = feed.lines().unwrap();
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
        let (_, lost_third) = feed.lines().unwrap();
        assert!(
            lost_third,
            "no-inode rotation into rename gap must report loss"
        );
        let (_, lost_third_again) = feed.lines().unwrap();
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
            !feed.drain_wakeups().unwrap(),
            "unrelated sibling in watched ancestor must not report a relevant wakeup"
        );
        let (lines, lost) = feed.lines().unwrap();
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
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
        assert!(!lost);
        assert_eq!(lines, vec![b"first-notice".to_vec()]);

        // Removing the observed feed directory invalidates the watch and reports
        // loss once; recreating it via a writer reattaches cleanly.
        let moved = tmp.path().join("ai/arc/feed.old");
        std::fs::rename(&feed_dir, &moved).unwrap();
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups().unwrap());
        let (_, lost_after_move) = feed.lines().unwrap();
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
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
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
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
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
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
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
        assert!(feed.drain_wakeups().unwrap());
        let (_, lost_after_move) = feed.lines().unwrap();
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
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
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

    /// Claim: a symlink resolving to a regular file is still refused at open.
    #[test]
    fn symlink_to_regular_file_refused_at_open() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("regular");
        std::fs::write(&file, b"not a directory").unwrap();
        let link = tmp.path().join("feed");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(
            Feed::open_in(link).is_err(),
            "symlink to regular file must fail Feed::open_in"
        );
    }

    /// Claim: moving and recreating a physical containing directory behind an
    /// unchanged directory symlink (relative or absolute) wakes the follower,
    /// cleans up stale watches so descriptor count stays bounded, and delivers
    /// subsequent notices automatically.
    #[test]
    fn symlink_physical_parent_move_reattaches_and_bounds_watches() {
        for relative in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let ai_dir = tmp.path().join("ai");
            let storage = tmp.path().join("storage");
            let physical_parent = storage.join("slot");
            let target_arc = physical_parent.join("arc");
            let feed_dir = ai_dir.join("arc/feed");
            std::fs::create_dir_all(&ai_dir).unwrap();
            std::fs::create_dir_all(&target_arc).unwrap();
            let link_target: PathBuf = if relative {
                PathBuf::from("../storage/slot/arc")
            } else {
                target_arc.clone()
            };
            std::os::unix::fs::symlink(&link_target, ai_dir.join("arc")).unwrap();
            assert!(append_test_line(&feed_dir, b"seed\n", ROTATE_AT, || {}));

            let mut feed = Feed::open_in(feed_dir.clone()).unwrap();
            let baseline_watches = feed.watches.len();
            assert!(feed.watching_dir());

            // Unrelated siblings in the physical parent must not wake an
            // attached feed.
            std::fs::write(physical_parent.join("unrelated"), b"noop").unwrap();
            assert!(
                !wait_readable(&feed, Duration::from_millis(120)),
                "unrelated physical-parent file woke attached symlinked feed"
            );

            for round in 0..3 {
                let moved = storage.join(format!("slot.old.{round}"));
                std::fs::rename(&physical_parent, &moved).unwrap();
                std::fs::create_dir_all(&target_arc).unwrap();
                let write_one = format!("round-{round}-first\n");
                assert!(append_test_line(
                    &feed_dir,
                    write_one.as_bytes(),
                    ROTATE_AT,
                    || {},
                ));

                assert!(
                    wait_readable(&feed, Duration::from_secs(2)),
                    "round {round} (relative={relative}): moving physical parent did not wake feed"
                );
                assert!(feed.drain_wakeups().unwrap());
                let (_, lost) = feed.lines().unwrap();
                assert!(
                    lost,
                    "round {round} (relative={relative}): physical parent move must report loss"
                );
                assert!(feed.watching_dir());
                assert_eq!(
                    feed.watches.len(),
                    baseline_watches,
                    "round {round} (relative={relative}): stale watches leaked after physical move"
                );

                let write_two = format!("round-{round}-followup\n");
                assert!(append_test_line(
                    &feed_dir,
                    write_two.as_bytes(),
                    ROTATE_AT,
                    || {},
                ));
                assert!(wait_readable(&feed, Duration::from_secs(2)));
                assert!(feed.drain_wakeups().unwrap());
                let (lines, lost_after) = feed.lines().unwrap();
                assert!(!lost_after);
                assert_eq!(lines, vec![format!("round-{round}-followup").into_bytes()]);
            }
        }
    }

    /// Claim: when a feed symlink becomes temporarily dangling, stale target
    /// watches are removed, unrelated siblings in both logical and physical
    /// parents stay quiet without re-signaling loss, and recreating the target
    /// behind the unchanged symlink reattaches cleanly with bounded watches.
    #[test]
    fn dangling_symlink_ignores_siblings_and_recovers_on_target_recreation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let ai_dir = tmp.path().join("ai");
        let target_parent = tmp.path().join("physical/real");
        let target_arc = target_parent.join("arc");
        let feed_dir = ai_dir.join("arc/feed");
        std::fs::create_dir_all(&ai_dir).unwrap();
        std::fs::create_dir_all(&target_arc).unwrap();
        std::os::unix::fs::symlink(&target_arc, ai_dir.join("arc")).unwrap();
        assert!(append_test_line(&feed_dir, b"seed\n", ROTATE_AT, || {}));

        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();
        let attached_watches = feed.watches.len();
        assert!(feed.watching_dir());

        // Move target away so the symlink becomes dangling.
        std::fs::rename(&target_arc, target_parent.join("arc.moved")).unwrap();
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups().unwrap());
        let (_, lost_on_break) = feed.lines().unwrap();
        assert!(lost_on_break, "becoming dangling must report loss once");
        assert!(!feed.watching_dir());
        assert!(
            feed.watches.len() < attached_watches,
            "stale target watches should be removed while dangling"
        );

        // Drain any asynchronous IN_IGNORED events from watch removal, then
        // verify unrelated siblings in both logical and physical parents stay
        // quiet and direct `lines()` calls do not re-trigger loss.
        let _ = feed.drain_wakeups().unwrap();
        std::fs::create_dir(ai_dir.join("unrelated-logical")).unwrap();
        std::fs::create_dir(target_parent.join("unrelated-physical")).unwrap();
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(
            !feed.drain_wakeups().unwrap(),
            "unrelated siblings while dangling must not report a relevant wakeup"
        );
        let (lines, lost_again) = feed.lines().unwrap();
        assert!(lines.is_empty());
        assert!(
            !lost_again,
            "staying in the same dangling state must not re-report loss"
        );

        // Recreate target behind the unchanged symlink and publish a notice.
        std::fs::create_dir(&target_arc).unwrap();
        assert!(append_test_line(
            &feed_dir,
            b"recovered\n",
            ROTATE_AT,
            || {}
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost_on_recover) = feed.lines().unwrap();
        assert!(
            lost_on_recover,
            "recovering from a dangling symlink must reconcile once"
        );
        assert_eq!(lines, vec![b"recovered".to_vec()]);
        assert!(feed.watching_dir());
        assert_eq!(feed.watches.len(), attached_watches);

        // Subsequent write delivers without loss.
        assert!(append_test_line(&feed_dir, b"steady\n", ROTATE_AT, || {}));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost_steady) = feed.lines().unwrap();
        assert!(!lost_steady);
        assert_eq!(lines, vec![b"steady".to_vec()]);
    }

    /// Claim: when a relative symlink and its missing target share the same
    /// parent directory inode, one watch preserves exact child-name filtering
    /// for both names, ignores unrelated siblings, and wakes on either target
    /// creation or link retargeting.
    #[test]
    fn shared_inode_relative_symlink_preserves_exact_child_filtering() {
        let tmp = tempfile::TempDir::new().unwrap();
        let ai_dir = tmp.path().join("ai");
        std::fs::create_dir_all(&ai_dir).unwrap();
        let arc_link = ai_dir.join("arc");
        let real_arc = ai_dir.join("real_arc");
        let feed_dir = arc_link.join("feed");
        std::os::unix::fs::symlink(Path::new("real_arc"), &arc_link).unwrap();

        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();
        assert!(!feed.watching_dir());
        let ai_id = stat_id(&ai_dir).unwrap();
        let ai_entries: Vec<_> = feed.watches.iter().filter(|w| w.id == ai_id).collect();
        assert_eq!(
            ai_entries.len(),
            1,
            "shared parent inode must consolidate into one watch entry"
        );
        assert_eq!(ai_entries[0].children.len(), 2);

        // Unrelated sibling in the shared parent stays quiet.
        std::fs::write(ai_dir.join("unrelated"), b"noop").unwrap();
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(!feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
        assert!(lines.is_empty() && !lost);

        // Creating the missing target wakes on `real_arc` and attaches.
        std::fs::create_dir(&real_arc).unwrap();
        assert!(append_test_line(
            &feed_dir,
            b"from-real-arc\n",
            ROTATE_AT,
            || {},
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
        assert!(
            lost,
            "recovering from dangling startup link reconciles once"
        );
        assert_eq!(lines, vec![b"from-real-arc".to_vec()]);
        assert!(feed.watching_dir());

        // Retargeting the symlink within the same shared parent wakes and
        // delivers from the new target.
        let other_arc = ai_dir.join("other_arc");
        std::fs::create_dir(&other_arc).unwrap();
        let tmp_link = ai_dir.join("arc.next");
        std::os::unix::fs::symlink(Path::new("other_arc"), &tmp_link).unwrap();
        std::fs::rename(&tmp_link, &arc_link).unwrap();
        assert!(append_test_line(
            &feed_dir,
            b"from-other-arc\n",
            ROTATE_AT,
            || {},
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
        assert!(lost);
        assert_eq!(lines, vec![b"from-other-arc".to_vec()]);
        assert!(feed.watching_dir());
    }

    struct ModeGuard {
        path: PathBuf,
        mode: u32,
    }

    impl Drop for ModeGuard {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
        }
    }

    fn set_mode(path: &Path, mode: u32) -> ModeGuard {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        ModeGuard {
            path: path.to_path_buf(),
            mode: 0o700,
        }
    }

    fn atomic_retarget(link: &Path, target: &Path) {
        let swap = link.with_file_name(format!(
            "{}.swap",
            link.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_file(&swap);
        std::os::unix::fs::symlink(target, &swap).unwrap();
        std::fs::rename(&swap, link).unwrap();
    }

    /// Claim: an inner symlink inside an owner-searchable/writable, unreadable
    /// (`0300`) parent is covered via an `IN_DONT_FOLLOW` symlink-inode watch
    /// and a parent child-watch on the unreadable directory; repeated atomic
    /// retargets (including hard-linked symlinks) and moves of the `0300`
    /// parent reconcile without user refresh, keep unrelated siblings quiet,
    /// and keep watch descriptors bounded.
    #[test]
    fn symlink_in_search_only_parent_tracks_retargets_and_bounds_watches() {
        let tmp = tempfile::TempDir::new().unwrap();
        let ai_dir = tmp.path().join("ai");
        let logical = tmp.path().join("logical");
        let store = tmp.path().join("store");
        let arc_0 = store.join("arc-0");
        std::fs::create_dir_all(&ai_dir).unwrap();
        std::fs::create_dir_all(&logical).unwrap();
        std::fs::create_dir_all(&arc_0).unwrap();

        let hop = logical.join("hop");
        let outer = ai_dir.join("arc");
        let feed_dir = outer.join("feed");
        std::os::unix::fs::symlink(&arc_0, &hop).unwrap();
        std::os::unix::fs::symlink(&hop, &outer).unwrap();
        assert!(append_test_line(&feed_dir, b"seed\n", ROTATE_AT, || {}));

        let _guard = set_mode(&logical, 0o300);

        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();
        let initial_fd = feed.fd();
        assert!(feed.watching_dir());
        assert!(
            feed.watches
                .iter()
                .any(|w| w.kind == WatchKind::Symlink && w.path == hop),
            "fallback must install an IN_DONT_FOLLOW watch on the symlink inode"
        );
        let baseline_watches = feed.watches.len();

        // Unrelated siblings inside the unreadable parent do not wake the fd;
        // unrelated siblings in its readable parent stay filtered and quiet.
        std::fs::write(logical.join("unrelated-inside"), b"noop").unwrap();
        assert!(
            !wait_readable(&feed, Duration::from_millis(120)),
            "unrelated sibling inside 0300 parent woke symlink watch"
        );
        std::fs::write(tmp.path().join("unrelated-outside"), b"noop").unwrap();
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(
            !feed.drain_wakeups().unwrap(),
            "unrelated sibling next to 0300 parent reported a relevant wakeup"
        );

        // Repeated atomic retargets leave old targets and feeds intact, deliver
        // writes on each new route, and keep descriptor count flat.
        for round in 1..=3 {
            let next_arc = store.join(format!("arc-{round}"));
            std::fs::create_dir_all(&next_arc).unwrap();
            atomic_retarget(&hop, &next_arc);
            assert!(arc_0.join("feed/events.jsonl").is_file());

            let first_msg = format!("retarget-{round}-first\n");
            assert!(append_test_line(
                &feed_dir,
                first_msg.as_bytes(),
                ROTATE_AT,
                || {},
            ));
            assert!(
                wait_readable(&feed, Duration::from_secs(2)),
                "round {round}: atomic retarget in 0300 parent did not wake feed"
            );
            assert!(feed.drain_wakeups().unwrap());
            let (lines, lost) = feed.lines().unwrap();
            assert!(lost, "round {round}: retarget must reconcile once");
            assert_eq!(lines, vec![format!("retarget-{round}-first").into_bytes()]);
            assert_eq!(
                feed.watches.len(),
                baseline_watches,
                "round {round}: watch descriptor count drifted after retarget"
            );

            let second_msg = format!("retarget-{round}-second\n");
            assert!(append_test_line(
                &feed_dir,
                second_msg.as_bytes(),
                ROTATE_AT,
                || {},
            ));
            assert!(wait_readable(&feed, Duration::from_secs(2)));
            assert!(feed.drain_wakeups().unwrap());
            let (lines, lost_after) = feed.lines().unwrap();
            assert!(!lost_after);
            assert_eq!(lines, vec![format!("retarget-{round}-second").into_bytes()]);
        }

        // Hard-linked symlink atomic replacement drops nlink without deleting
        // the inode; IN_ATTRIB must still wake and reconcile.
        let hard_alias = logical.join("hop.hard");
        let old_c = std::ffi::CString::new(hop.as_os_str().as_encoded_bytes()).unwrap();
        let new_c = std::ffi::CString::new(hard_alias.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: both paths are valid NUL-terminated strings; flags=0 links the symlink itself.
        assert_eq!(
            unsafe {
                libc::linkat(
                    libc::AT_FDCWD,
                    old_c.as_ptr(),
                    libc::AT_FDCWD,
                    new_c.as_ptr(),
                    0,
                )
            },
            0
        );
        let arc_hard = store.join("arc-hard");
        std::fs::create_dir_all(&arc_hard).unwrap();
        atomic_retarget(&hop, &arc_hard);
        assert!(append_test_line(
            &feed_dir,
            b"after-hardlink-retarget\n",
            ROTATE_AT,
            || {},
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
        assert!(lost);
        assert_eq!(lines, vec![b"after-hardlink-retarget".to_vec()]);
        assert_eq!(feed.watches.len(), baseline_watches);

        // Moving the unreadable 0300 parent itself wakes via its readable parent's
        // child watch and reattaches cleanly.
        let moved_logical = tmp.path().join("logical.old");
        let _moved_guard = ModeGuard {
            path: moved_logical.clone(),
            mode: 0o700,
        };
        std::fs::rename(&logical, &moved_logical).unwrap();
        std::fs::create_dir(&logical).unwrap();
        let arc_moved_parent = store.join("arc-moved-parent");
        std::fs::create_dir_all(&arc_moved_parent).unwrap();
        std::os::unix::fs::symlink(&arc_moved_parent, &hop).unwrap();
        let _guard2 = set_mode(&logical, 0o300);

        assert!(append_test_line(
            &feed_dir,
            b"after-0300-parent-move\n",
            ROTATE_AT,
            || {},
        ));
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups().unwrap());
        let (lines, lost) = feed.lines().unwrap();
        assert!(lost);
        assert_eq!(lines, vec![b"after-0300-parent-move".to_vec()]);
        assert_eq!(feed.watches.len(), baseline_watches);
        assert_eq!(
            feed.fd(),
            initial_fd,
            "reattachment must keep Feed::fd() stable"
        );
    }

    /// Claim: truly unwatchable layouts (missing entry in an unreadable parent,
    /// consecutive unreadable directories, or losing coverage at reattachment
    /// when a symlink in a `0300` parent is unlinked or moved away) fail
    /// explicitly without retaining stale watches.
    #[test]
    fn unwatchable_coverage_fails_at_open_and_reattach_without_stale_watches() {
        // Case 1: missing feed directory inside a 0300 parent fails at open.
        {
            let tmp = tempfile::TempDir::new().unwrap();
            let secret = tmp.path().join("secret");
            std::fs::create_dir(&secret).unwrap();
            let _guard = set_mode(&secret, 0o300);
            assert!(
                Feed::open_in(secret.join("feed")).is_err(),
                "missing feed inside unreadable parent must fail open"
            );
        }

        // Case 2: two consecutive unreadable directories fail at open.
        {
            let tmp = tempfile::TempDir::new().unwrap();
            let outer = tmp.path().join("outer");
            let inner = outer.join("inner");
            let feed_dir = inner.join("feed");
            std::fs::create_dir_all(&feed_dir).unwrap();
            let _inner_guard = set_mode(&inner, 0o300);
            let _outer_guard = set_mode(&outer, 0o300);
            assert!(
                Feed::open_in(feed_dir).is_err(),
                "two consecutive unreadable ancestors must fail open"
            );
        }

        // Case 3 & 4: unlinking or renaming away a symlink inside a 0300 parent
        // leaves a missing entry in an unreadable parent; reattachment fails
        // explicitly and clears held watches.
        for rename_away in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let ai_dir = tmp.path().join("ai");
            let logical = tmp.path().join("logical");
            let real = tmp.path().join("store/arc-a");
            std::fs::create_dir_all(&ai_dir).unwrap();
            std::fs::create_dir_all(&logical).unwrap();
            std::fs::create_dir_all(&real).unwrap();
            let hop = logical.join("hop");
            let outer = ai_dir.join("arc");
            let feed_dir = outer.join("feed");
            std::os::unix::fs::symlink(&real, &hop).unwrap();
            std::os::unix::fs::symlink(&hop, &outer).unwrap();
            assert!(append_test_line(&feed_dir, b"seed\n", ROTATE_AT, || {}));

            let _guard = set_mode(&logical, 0o300);
            let mut feed = Feed::open_in(feed_dir).unwrap();
            assert!(feed.watching_dir());

            if rename_away {
                std::fs::rename(&hop, logical.join("hop.away")).unwrap();
            } else {
                std::fs::remove_file(&hop).unwrap();
            }
            assert!(
                wait_readable(&feed, Duration::from_secs(2)),
                "removing/moving symlink (rename_away={rename_away}) must wake feed"
            );
            assert!(
                feed.drain_wakeups().is_err(),
                "missing entry inside unreadable parent at reattach must fail explicitly"
            );
            assert!(
                feed.watches.is_empty(),
                "failed reattachment must not retain stale watches"
            );
        }
    }
}
