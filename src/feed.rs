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
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub(crate) const SCHEMA: &str = "arc-workspace-feed/1";
pub(crate) const FILE: &str = "events.jsonl";
pub(crate) const PREVIOUS: &str = "events.jsonl.1";
const ROTATE_LOCK: &str = "rotate.lock";
const ROTATE_AT: u64 = 1 << 20;

const DIR_EVENTS: u32 = libc::IN_ONLYDIR
    | libc::IN_MODIFY
    | libc::IN_CREATE
    | libc::IN_MOVED_TO
    | libc::IN_MOVED_FROM
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

const ANCESTOR_EVENTS: u32 = libc::IN_ONLYDIR
    | libc::IN_CREATE
    | libc::IN_MOVED_TO
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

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

/// Acquire the exclusive writer lock for `dir`, creating `dir` on demand and
/// retrying if the lock file was replaced while waiting.
fn lock_feed_dir(dir: &Path) -> Option<std::fs::File> {
    let lock_path = dir.join(ROTATE_LOCK);
    for _ in 0..3 {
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
            return None;
        };
        loop {
            // SAFETY: `flock` reads only the descriptor, which `lock` keeps open;
            // the lock is released when `lock` closes.
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == 0 {
                break;
            }
            if std::io::Error::last_os_error().kind() != ErrorKind::Interrupted {
                return None;
            }
        }
        crate::gitio::forget_answers();
        let locked_id = file_id(&lock);
        let live_id = stat_id(&lock_path);
        if locked_id.is_some() && locked_id == live_id {
            return Some(lock);
        }
    }
    None
}

/// Append one notice as a single write under the feed writer lock, then rotate
/// when the file has grown past its bound.
fn append(notice: &serde_json::Value) {
    let Some(dir) = dir() else {
        return;
    };
    let mut line = notice.to_string();
    line.push('\n');
    append_line_at(&dir, line.as_bytes(), ROTATE_AT, || {});
}

/// Serialized feed writer critical section: acquire `rotate.lock`, open the
/// active file, append `line`, check its length against `rotate_at`, and move
/// it to `events.jsonl.1` before releasing the lock. Once renamed away from
/// `events.jsonl`, no writer holds a descriptor for that generation.
fn append_line_at(dir: &Path, line: &[u8], rotate_at: u64, after_open: impl FnOnce()) {
    let Some(_lock) = lock_feed_dir(dir) else {
        return;
    };
    let current = dir.join(FILE);
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&current)
    else {
        return;
    };
    after_open();
    if file.write_all(line).is_err() {
        return;
    }
    if file
        .metadata()
        .is_ok_and(|metadata| metadata.len() > rotate_at)
    {
        let _ = std::fs::rename(&current, dir.join(PREVIOUS));
    }
}

struct WatchTarget {
    wd: libc::c_int,
    path: PathBuf,
    is_dir: bool,
}

/// The feed file, followed from where the watch started across rotation and
/// deferred directory creation.
pub(crate) struct Feed {
    dir: PathBuf,
    inotify: OwnedFd,
    watch: Option<WatchTarget>,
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
        self.watch.as_ref().is_some_and(|target| target.is_dir)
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
            watch: None,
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

    /// Attach inotify to `self.dir`, or to its nearest existing searchable
    /// ancestor when `self.dir` is absent, re-checking the missing child after
    /// attaching to close creation races.
    fn attach_watch(&mut self, allow_non_dir_fallback: bool) -> Result<()> {
        for _ in 0..16 {
            let mut child_missing: Option<&Path> = None;
            let mut attached = None;
            for candidate in self.dir.ancestors() {
                if candidate.as_os_str().is_empty() {
                    break;
                }
                let is_dir = candidate == self.dir;
                if self
                    .watch
                    .as_ref()
                    .is_some_and(|current| current.path == candidate)
                {
                    return Ok(());
                }
                let mask = if is_dir { DIR_EVENTS } else { ANCESTOR_EVENTS };
                match add_inotify_watch(self.inotify.as_raw_fd(), candidate, mask) {
                    Ok(wd) => {
                        attached = Some((wd, candidate.to_path_buf(), is_dir));
                        break;
                    }
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        child_missing = Some(candidate);
                    }
                    Err(error)
                        if allow_non_dir_fallback
                            && error.raw_os_error() == Some(libc::ENOTDIR) =>
                    {
                        self.lost = true;
                        child_missing = Some(candidate);
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("cannot watch {}", candidate.display()));
                    }
                }
            }
            let Some((wd, path, is_dir)) = attached else {
                anyhow::bail!(
                    "cannot watch {}: no existing parent directory",
                    self.dir.display()
                );
            };
            if let Some(previous) = self.watch.replace(WatchTarget { wd, path, is_dir }) {
                if previous.wd != wd {
                    remove_inotify_watch(self.inotify.as_raw_fd(), previous.wd);
                }
            }
            if is_dir {
                return Ok(());
            }
            let Some(child) = child_missing else {
                return Ok(());
            };
            match std::fs::metadata(child) {
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
                Ok(metadata) if metadata.is_dir() => continue,
                Ok(_) if allow_non_dir_fallback => {
                    self.lost = true;
                    return Ok(());
                }
                Ok(_) => {
                    anyhow::bail!("cannot watch {}: not a directory", child.display());
                }
                Err(error)
                    if allow_non_dir_fallback && error.raw_os_error() == Some(libc::ENOTDIR) =>
                {
                    self.lost = true;
                    return Ok(());
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot watch {}", child.display()));
                }
            }
        }
        anyhow::bail!("cannot stabilize watch on {}", self.dir.display())
    }

    fn reattach_best_effort(&mut self) {
        if self.attach_watch(true).is_err() {
            self.lost = true;
        }
    }

    /// Discard queued inotify events, advance or restore the directory watch
    /// when needed, and report whether the active watch woke.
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
                    self.lost = true;
                    woke = true;
                }
                break;
            }
            let mut at = 0;
            while at + 16 <= count as usize {
                let wd = i32::from_ne_bytes(buffer[at..at + 4].try_into().unwrap());
                let mask = u32::from_ne_bytes(buffer[at + 4..at + 8].try_into().unwrap());
                let len = u32::from_ne_bytes(buffer[at + 12..at + 16].try_into().unwrap());
                at += 16 + len as usize;

                if mask & libc::IN_Q_OVERFLOW != 0 {
                    self.lost = true;
                    woke = true;
                    reattach = true;
                    continue;
                }
                let Some(active) = self.watch.as_ref() else {
                    reattach = true;
                    continue;
                };
                if wd != active.wd {
                    continue;
                }
                woke = true;
                let invalidated =
                    mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0;
                if invalidated {
                    let was_dir = active.is_dir;
                    let active_wd = active.wd;
                    self.watch = None;
                    if mask & libc::IN_IGNORED == 0 {
                        remove_inotify_watch(self.inotify.as_raw_fd(), active_wd);
                    }
                    if was_dir {
                        self.lost = true;
                        self.file = None;
                        self.carry.clear();
                        self.known_previous = None;
                    }
                    reattach = true;
                } else if !active.is_dir {
                    reattach = true;
                }
            }
        }
        if reattach || !self.watching_dir() {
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
        if !self.watching_dir() {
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
    use std::sync::mpsc;
    use std::time::Duration;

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
        append_line_at(&feed_dir, b"seed\n", rotate_at, || {});
        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();

        let (opened_tx, opened_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (second_tx, second_rx) = mpsc::channel();

        let dir1 = feed_dir.clone();
        let first = std::thread::spawn(move || {
            append_line_at(&dir1, b"first-writer-notice\n", rotate_at, || {
                opened_tx.send(()).unwrap();
                release_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("release first writer");
            });
        });
        opened_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first writer opened active feed");

        let dir2 = feed_dir.clone();
        let big = format!("{}\n", "B".repeat(128)).into_bytes();
        let big_expected = big[..big.len() - 1].to_vec();
        let second = std::thread::spawn(move || {
            append_line_at(&dir2, &big, rotate_at, || {
                second_tx.send(()).unwrap();
            });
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

        append_line_at(&feed_dir, b"replacement-notice\n", rotate_at, || {});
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
        append_line_at(&feed_dir, b"initial\n", rotate_at, || {});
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
            append_line_at(&feed_dir, &tail, rotate_at, || {});
            assert!(!feed_dir.join(FILE).exists(), "tail write should rotate");
            append_line_at(&feed_dir, b"replacement\n", rotate_at, || {});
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
        append_line_at(&feed_dir, b"seed\n", rotate_at, || {});
        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();

        // Generation 1 (held) rotates to .1, then generation 2 is created and
        // also rotates to .1, leaving `events.jsonl` absent (rename gap).
        append_line_at(&feed_dir, b"gen1-exceeds-threshold\n", rotate_at, || {});
        append_line_at(&feed_dir, b"gen2-exceeds-threshold\n", rotate_at, || {});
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
        append_line_at(&feed_dir, b"gen3-exceeds-threshold\n", rotate_at, || {});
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
    /// nearest existing ancestor, attaches once a writer creates both directory
    /// and file, and recovers after the observed feed directory is moved away
    /// and later recreated.
    #[test]
    fn read_only_open_watches_ancestor_and_recovers_invalidation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let feed_dir = tmp.path().join("ai/arc/feed");
        let mut feed = Feed::open_in(feed_dir.clone()).unwrap();
        assert!(!tmp.path().join("ai").exists(), "open must create nothing");

        // Creating an unrelated sibling in the watched ancestor must not signal
        // loss or produce lines.
        std::fs::write(tmp.path().join("unrelated"), b"noop").unwrap();
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        let _ = feed.drain_wakeups();
        let (lines, lost) = feed.lines();
        assert!(!lost);
        assert!(lines.is_empty());

        // A writer creates the nested directories and publishes the first notice
        // before the follower wakes.
        append_line_at(&feed_dir, b"first-notice\n", ROTATE_AT, || {});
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

        append_line_at(&feed_dir, b"after-recreate\n", ROTATE_AT, || {});
        assert!(wait_readable(&feed, Duration::from_secs(2)));
        assert!(feed.drain_wakeups());
        let (lines, lost) = feed.lines();
        assert!(!lost);
        assert_eq!(lines, vec![b"after-recreate".to_vec()]);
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
