//! Named host admission, shared by every project in an account.

use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

pub const WAITER: &str = "--arc-exclusive-wait";
pub const RECEIPT_SCHEMA: &str = "arc-exclusive-admission/1";
const RECENT_RECEIPT_LIMIT: usize = 64;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Landing,
    Acceptance,
    #[default]
    Implementation,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Landing => "landing",
            Self::Acceptance => "acceptance",
            Self::Implementation => "implementation",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Waiting,
    Admitted,
    Expired,
    Cancelled,
    Finished,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Admitted => "admitted",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
            Self::Finished => "finished",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Expired | Self::Cancelled | Self::Finished)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerIdentity {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_start_ticks: Option<u64>,
    pub project: String,
    pub change: String,
    pub gate: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub schema: String,
    pub request_id: String,
    pub name: String,
    pub role: Role,
    pub arrival_seq: u64,
    pub arrival_ns: u64,
    pub arrived_at: String,
    pub owner: OwnerIdentity,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    pub admission_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ns: Option<u64>,
    pub deadline_at: String,
    pub waited_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockStatus {
    pub name: String,
    pub key: String,
    pub held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<Receipt>,
    pub waiters: Vec<Receipt>,
    pub recent: Vec<Receipt>,
}

#[derive(Clone)]
pub struct Request {
    pub name: String,
    pub admission: Duration,
    pub role: Role,
}

impl Request {
    pub fn for_gate(gate: &crate::gates::Gate) -> Option<Self> {
        gate.exclusive.as_ref().map(|name| Self {
            name: name.clone(),
            admission: gate.admission.unwrap_or(Duration::from_secs(60)),
            role: Role::Implementation,
        })
    }

    pub fn with_role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }
}

/// Active exclusive admission lease. Dropping it releases the lock and records
/// the durable `finished` transition unless ownership was transferred to the
/// command holder via [`Lease::into_finish_handle`].
pub struct Lease {
    file: Option<File>,
    state_dir: PathBuf,
    lock_path: PathBuf,
    request_id: String,
    finished: bool,
}

impl Lease {
    pub(crate) fn as_raw_fd(&self) -> RawFd {
        self.file
            .as_ref()
            .expect("active exclusive lease retains its lock file")
            .as_raw_fd()
    }

    /// Release the parent's copy of the lock descriptor after a child holder
    /// process has inherited it, returning a handle that marks the durable
    /// receipt finished once that holder exits.
    pub(crate) fn into_finish_handle(mut self) -> FinishHandle {
        self.finished = true;
        drop(self.file.take());
        FinishHandle {
            state_dir: self.state_dir.clone(),
            lock_path: self.lock_path.clone(),
            request_id: self.request_id.clone(),
            done: false,
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        drop(self.file.take());
        let _ = mark_finished(&self.state_dir, &self.lock_path, &self.request_id);
    }
}

/// Finalizes a durable admission receipt after the command holder owning the
/// inherited exclusive lock descriptor has exited.
pub(crate) struct FinishHandle {
    state_dir: PathBuf,
    lock_path: PathBuf,
    request_id: String,
    done: bool,
}

impl FinishHandle {
    pub(crate) fn finish(mut self) {
        if self.done {
            return;
        }
        self.done = true;
        let _ = mark_finished(&self.state_dir, &self.lock_path, &self.request_id);
    }
}

#[derive(Serialize, Deserialize)]
struct LockOwnerFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid_start_ticks: Option<u64>,
    project: String,
    change: String,
    gate: String,
    started_ns: Option<u64>,
}

struct WaiterChild(Child);

impl WaiterChild {
    fn spawn(lock_fd: RawFd) -> Result<Self> {
        let parent = std::process::id();
        #[allow(
            clippy::disallowed_methods,
            reason = "The Arc admission waiter owns supervision, not a project program."
        )]
        let mut command = crate::child_command::command(std::env::current_exe()?);
        command
            .arg(WAITER)
            .arg(lock_fd.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: only async-signal-safe calls run before exec. The helper cannot
        // remain blocked after its launcher dies, including a death during spawn.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                    || libc::getppid() != parent as i32
                    || libc::fcntl(lock_fd, libc::F_SETFD, 0) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self(
            command.spawn().context("cannot start exclusive wait")?,
        ))
    }

    fn pipe_fd(&self) -> Result<RawFd> {
        self.0
            .stdout
            .as_ref()
            .map(AsRawFd::as_raw_fd)
            .context("exclusive wait pipe unavailable")
    }

    fn wait_success(&mut self) -> Result<()> {
        anyhow::ensure!(self.0.wait()?.success(), "exclusive lock wait failed");
        Ok(())
    }
}

impl Drop for WaiterChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct WatchSet {
    inotify: OwnedFd,
}

impl WatchSet {
    fn arm(state_dir: &Path, lock_path: &Path) -> Result<Self> {
        // SAFETY: inotify_init1 takes flags only and returns a fresh descriptor.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("cannot initialize inotify");
        }
        // SAFETY: inotify_init1 succeeded and returned an owned descriptor.
        let watch = Self {
            inotify: unsafe { OwnedFd::from_raw_fd(fd) },
        };
        watch.add(
            state_dir,
            libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB | libc::IN_DONT_FOLLOW,
        )?;
        watch.add(
            &receipts_dir(state_dir),
            libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_DONT_FOLLOW,
        )?;
        watch.add(
            &waiters_dir(state_dir),
            libc::IN_CLOSE_WRITE | libc::IN_DELETE | libc::IN_DONT_FOLLOW,
        )?;
        watch.add(
            lock_path,
            libc::IN_CLOSE_WRITE | libc::IN_MODIFY | libc::IN_DONT_FOLLOW,
        )?;
        Ok(watch)
    }

    fn add(&self, path: &Path, mask: u32) -> Result<()> {
        let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .context("exclusive watch path contains NUL")?;
        // SAFETY: inotify fd is owned and cpath is NUL-terminated.
        if unsafe { libc::inotify_add_watch(self.inotify.as_raw_fd(), cpath.as_ptr(), mask) } < 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("cannot watch {}", path.display()));
        }
        Ok(())
    }

    fn drain(&self) {
        let mut buf = [0_u8; 4096];
        loop {
            // SAFETY: non-blocking read into our local buffer from owned inotify fd.
            let n =
                unsafe { libc::read(self.inotify.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }

    fn as_raw_fd(&self) -> RawFd {
        self.inotify.as_raw_fd()
    }
}

enum PollOutcome {
    LockReady,
    StateChanged,
    Timeout,
}

fn poll_event_or_lock(
    inotify_fd: RawFd,
    lock_pipe_fd: Option<RawFd>,
    deadline: Instant,
) -> std::io::Result<PollOutcome> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(PollOutcome::Timeout);
        }
        let milliseconds = remaining
            .as_millis()
            .saturating_add(u128::from(
                !remaining.subsec_nanos().is_multiple_of(1_000_000),
            ))
            .min(i32::MAX as u128) as i32;
        let mut fds = [
            libc::pollfd {
                fd: inotify_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: lock_pipe_fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let count = if lock_pipe_fd.is_some() { 2 } else { 1 };
        // SAFETY: `fds` holds `count` initialized pollfd structs.
        let result = unsafe { libc::poll(fds.as_mut_ptr(), count, milliseconds) };
        if result > 0 {
            if lock_pipe_fd.is_some() && fds[1].revents != 0 {
                return Ok(PollOutcome::LockReady);
            }
            if fds[0].revents != 0 {
                return Ok(PollOutcome::StateChanged);
            }
            continue;
        }
        if result == 0 {
            if Instant::now() >= deadline {
                return Ok(PollOutcome::Timeout);
            }
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
        crate::interruption::check().map_err(std::io::Error::other)?;
    }
}

fn exclusive_root() -> Result<PathBuf> {
    // Lock names share one account namespace even when projects relocate their ledgers.
    let home = crate::config::sandbox()?.unwrap_or(crate::config::real_home()?);
    Ok(crate::config::ai_home_under(&home).join("arc/exclusive"))
}

pub(crate) fn lock_key(name: &str) -> String {
    hex::encode(Sha256::digest(name.as_bytes()))
}

fn lock_path_for(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{key}.lock"))
}

fn state_dir_for(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{key}.d"))
}

fn receipts_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("receipts")
}

fn waiters_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("waiters")
}

fn meta_lock_path(state_dir: &Path) -> PathBuf {
    state_dir.join("meta.lock")
}

fn seq_path(state_dir: &Path) -> PathBuf {
    state_dir.join("seq")
}

fn name_path(state_dir: &Path) -> PathBuf {
    state_dir.join("name")
}

fn wake_path(state_dir: &Path) -> PathBuf {
    state_dir.join("wake")
}

fn waiter_lock_path(state_dir: &Path, request_id: &str) -> PathBuf {
    waiters_dir(state_dir).join(format!("{request_id}.lock"))
}

fn receipt_path(state_dir: &Path, request_id: &str) -> PathBuf {
    receipts_dir(state_dir).join(format!("{request_id}.json"))
}

fn ensure_safe_dir(path: &Path) -> Result<()> {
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

fn ensure_state_layout(root: &Path, key: &str, name: &str) -> Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(root)?;
    ensure_safe_dir(root)?;
    let state_dir = state_dir_for(root, key);
    ensure_safe_dir(&state_dir)?;
    ensure_safe_dir(&receipts_dir(&state_dir))?;
    ensure_safe_dir(&waiters_dir(&state_dir))?;
    let name_file = name_path(&state_dir);
    if !name_file.exists() {
        let _ = write_atomic_file(&name_file, name.as_bytes());
    }
    Ok((lock_path_for(root, key), state_dir))
}

fn open_regular_rw(path: &Path) -> Result<File> {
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

fn open_existing_regular_ro(path: &Path) -> std::io::Result<Option<File>> {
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

fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<()> {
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

fn touch_wake(state_dir: &Path) {
    let path = wake_path(state_dir);
    if let Ok(mut file) = open_regular_rw(&path) {
        let _ = file.seek(SeekFrom::Start(0));
        let _ = file.write_all(b"1");
        let _ = file.flush();
    }
}

fn lock_meta_exclusive(state_dir: &Path) -> Result<File> {
    let file = open_regular_rw(&meta_lock_path(state_dir))?;
    loop {
        // SAFETY: flock borrows a descriptor owned by `file`.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error).context("cannot acquire exclusive metadata lock");
        }
    }
}

fn lock_meta_shared_if_exists(state_dir: &Path) -> Result<Option<File>> {
    let Some(file) = open_existing_regular_ro(&meta_lock_path(state_dir))? else {
        return Ok(None);
    };
    loop {
        // SAFETY: flock(LOCK_SH) works on O_RDONLY descriptors on Linux.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) } == 0 {
            return Ok(Some(file));
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error).context("cannot acquire shared exclusive metadata lock");
        }
    }
}

fn next_arrival_seq(state_dir: &Path) -> Result<u64> {
    let path = seq_path(state_dir);
    let current = match open_existing_regular_ro(&path)? {
        Some(mut file) => {
            let mut text = String::new();
            file.read_to_string(&mut text)?;
            text.trim().parse::<u64>().unwrap_or(0)
        }
        None => 0,
    };
    let next = current.saturating_add(1);
    write_atomic_file(&path, next.to_string().as_bytes())?;
    Ok(next)
}

fn write_receipt(state_dir: &Path, receipt: &Receipt) -> Result<()> {
    let bytes = serde_json::to_vec(receipt)?;
    write_atomic_file(&receipt_path(state_dir, &receipt.request_id), &bytes)
}

fn read_all_receipts(state_dir: &Path) -> Result<Vec<Receipt>> {
    let dir = receipts_dir(state_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut receipts = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let Ok(Some(file)) = open_existing_regular_ro(&entry.path()) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.take(65536).read_to_end(&mut bytes).is_err() {
            continue;
        }
        if let Ok(receipt) = serde_json::from_slice::<Receipt>(&bytes) {
            receipts.push(receipt);
        }
    }
    receipts.sort_by_key(|receipt| (receipt.arrival_seq, receipt.arrival_ns));
    Ok(receipts)
}

fn prune_terminal_receipts(state_dir: &Path, receipts: &[Receipt]) {
    let mut terminal: Vec<&Receipt> = receipts
        .iter()
        .filter(|receipt| receipt.state.is_terminal())
        .collect();
    if terminal.len() <= RECENT_RECEIPT_LIMIT {
        return;
    }
    terminal.sort_by_key(|receipt| (receipt.arrival_seq, receipt.arrival_ns));
    let to_remove = terminal.len() - RECENT_RECEIPT_LIMIT;
    for receipt in terminal.into_iter().take(to_remove) {
        let _ = fs::remove_file(receipt_path(state_dir, &receipt.request_id));
    }
}

/// Read field 22 (`starttime` in clock ticks since boot) from `/proc/<pid>/stat`.
pub(crate) fn proc_start_ticks(pid: u32) -> Option<u64> {
    let contents = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let comm_end = contents.rfind(')')?;
    let after_comm = contents.get(comm_end + 1..)?;
    // Field 3 (`state`) is index 0 after `')'`, so field 22 (`starttime`) is index 19.
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

fn is_process_alive(pid: u32, expected_start_ticks: Option<u64>) -> bool {
    let Some(live_ticks) = proc_start_ticks(pid) else {
        return false;
    };
    match expected_start_ticks {
        Some(recorded) => live_ticks == recorded,
        None => true,
    }
}

fn is_waiter_alive(state_dir: &Path, receipt: &Receipt) -> bool {
    let path = waiter_lock_path(state_dir, &receipt.request_id);
    match open_existing_regular_ro(&path) {
        Ok(Some(file)) => {
            // SAFETY: non-blocking flock probe on an owned fd.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                // Nobody holds the waiter lock: waiter exited or crashed.
                drop(file);
                false
            } else {
                std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
            }
        }
        Ok(None) => is_process_alive(receipt.owner.pid, receipt.owner.pid_start_ticks),
        Err(_) => is_process_alive(receipt.owner.pid, receipt.owner.pid_start_ticks),
    }
}

fn read_lock_owner(lock_path: &Path) -> Option<LockOwnerFile> {
    let file = open_existing_regular_ro(lock_path).ok()??;
    let mut bytes = Vec::new();
    file.take(65536).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice::<LockOwnerFile>(&bytes).ok()
}

/// Probe whether `<key>.lock` is currently held by any open file description.
fn probe_lock_held(lock_path: &Path) -> bool {
    let Ok(Some(file)) = open_existing_regular_ro(lock_path) else {
        return false;
    };
    // SAFETY: non-blocking flock probe on an owned fresh open file description.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        drop(file);
        false
    } else {
        std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
    }
}

fn rfc3339_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn rfc3339_after(duration: Duration) -> String {
    let delta = chrono::Duration::from_std(duration).unwrap_or_else(|_| chrono::Duration::zero());
    (Utc::now() + delta).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn waited_ms_since(arrival_ns: u64, now_ns: Option<u64>) -> u64 {
    now_ns
        .map(|now| now.saturating_sub(arrival_ns) / 1_000_000)
        .unwrap_or(0)
}

enum LockHolderProbe<'a> {
    AcquiredBy(&'a str),
    ProbeFile,
}

/// Reconcile dead/interrupted waiters and stale `admitted` receipts on disk
/// under `meta.lock`, recomputing 1-based queue positions for all live waiters.
fn reconcile_on_disk(
    state_dir: &Path,
    lock_path: &Path,
    probe: LockHolderProbe<'_>,
) -> Result<(Vec<Receipt>, bool)> {
    let mut receipts = read_all_receipts(state_dir)?;
    let now_ns = crate::verification_timing::monotonic_ns();
    let now_wall = rfc3339_now();
    let mut mutated = false;

    let active_holder_id: Option<String> = match probe {
        LockHolderProbe::AcquiredBy(id) => Some(id.to_string()),
        LockHolderProbe::ProbeFile => {
            if probe_lock_held(lock_path) {
                read_lock_owner(lock_path).and_then(|owner| owner.request_id)
            } else {
                None
            }
        }
    };

    for receipt in &mut receipts {
        match receipt.state {
            State::Admitted => {
                if active_holder_id.as_deref() != Some(receipt.request_id.as_str()) {
                    receipt.state = State::Finished;
                    receipt.position = None;
                    receipt.finished_at.get_or_insert_with(|| now_wall.clone());
                    receipt.finished_ns = receipt.finished_ns.or(now_ns);
                    write_receipt(state_dir, receipt)?;
                    mutated = true;
                }
            }
            State::Waiting => {
                if !is_waiter_alive(state_dir, receipt) {
                    receipt.state = State::Cancelled;
                    receipt.position = None;
                    receipt.waited_ms = waited_ms_since(receipt.arrival_ns, now_ns);
                    receipt.finished_at = Some(now_wall.clone());
                    receipt.finished_ns = now_ns;
                    receipt.reason = Some("interrupted-waiter".to_string());
                    write_receipt(state_dir, receipt)?;
                    let _ = fs::remove_file(waiter_lock_path(state_dir, &receipt.request_id));
                    mutated = true;
                }
            }
            State::Expired | State::Cancelled | State::Finished => {}
        }
    }

    // Recompute 1-based FIFO queue positions for remaining live waiters.
    let mut position = 1usize;
    for receipt in &mut receipts {
        if receipt.state == State::Waiting {
            if receipt.position != Some(position) {
                receipt.position = Some(position);
                write_receipt(state_dir, receipt)?;
                mutated = true;
            }
            position += 1;
        }
    }

    if mutated {
        prune_terminal_receipts(state_dir, &receipts);
        touch_wake(state_dir);
    }

    Ok((receipts, mutated))
}

fn mark_finished(state_dir: &Path, lock_path: &Path, request_id: &str) -> Result<()> {
    let _meta = lock_meta_exclusive(state_dir)?;
    let path = receipt_path(state_dir, request_id);
    if let Ok(Some(file)) = open_existing_regular_ro(&path) {
        let mut bytes = Vec::new();
        if file.take(65536).read_to_end(&mut bytes).is_ok() {
            if let Ok(mut receipt) = serde_json::from_slice::<Receipt>(&bytes) {
                if receipt.state == State::Admitted {
                    receipt.state = State::Finished;
                    receipt.position = None;
                    receipt.finished_at = Some(rfc3339_now());
                    receipt.finished_ns = crate::verification_timing::monotonic_ns();
                    write_receipt(state_dir, &receipt)?;
                }
            }
        }
    }
    let _ = reconcile_on_disk(state_dir, lock_path, LockHolderProbe::ProbeFile);
    touch_wake(state_dir);
    Ok(())
}

fn write_lock_owner(file: &mut File, receipt: &Receipt) -> Result<()> {
    let owner = LockOwnerFile {
        request_id: Some(receipt.request_id.clone()),
        name: Some(receipt.name.clone()),
        role: Some(receipt.role),
        pid: Some(receipt.owner.pid),
        pid_start_ticks: receipt.owner.pid_start_ticks,
        project: receipt.owner.project.clone(),
        change: receipt.owner.change.clone(),
        gate: receipt.owner.gate.clone(),
        started_ns: receipt.admitted_ns,
    };
    file.seek(SeekFrom::Start(0))?;
    file.set_len(0)?;
    serde_json::to_writer(&mut *file, &owner)?;
    file.flush()?;
    Ok(())
}

fn format_holder_summary(owner: Option<&LockOwnerFile>) -> String {
    match owner {
        Some(owner) => {
            let held_ms = owner
                .started_ns
                .zip(crate::verification_timing::monotonic_ns())
                .map(|(start, end)| end.saturating_sub(start) / 1_000_000)
                .unwrap_or(0);
            format!(
                "project {}, change {}, gate {}, held for {:.3}s",
                owner.project,
                owner.change,
                owner.gate,
                held_ms as f64 / 1000.0
            )
        }
        None => "holder details pending".to_string(),
    }
}

fn emit_stderr_line(line: &str) {
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
    let _ = stderr.flush();
}

struct WaitingCleanup {
    state_dir: PathBuf,
    lock_path: PathBuf,
    request_id: String,
    waiter_lock: Option<File>,
    started: Instant,
    active: bool,
}

impl WaitingCleanup {
    fn disarm(&mut self) {
        self.active = false;
        drop(self.waiter_lock.take());
        let _ = fs::remove_file(waiter_lock_path(&self.state_dir, &self.request_id));
    }

    fn cancel(&mut self, reason: &str) {
        if !self.active {
            return;
        }
        self.active = false;
        let waited_ms = self.started.elapsed().as_millis() as u64;
        if let Ok(_meta) = lock_meta_exclusive(&self.state_dir) {
            let path = receipt_path(&self.state_dir, &self.request_id);
            if let Ok(Some(file)) = open_existing_regular_ro(&path) {
                let mut bytes = Vec::new();
                if file.take(65536).read_to_end(&mut bytes).is_ok() {
                    if let Ok(mut receipt) = serde_json::from_slice::<Receipt>(&bytes) {
                        if receipt.state == State::Waiting {
                            receipt.state = State::Cancelled;
                            receipt.position = None;
                            receipt.waited_ms = waited_ms;
                            receipt.finished_at = Some(rfc3339_now());
                            receipt.finished_ns = crate::verification_timing::monotonic_ns();
                            receipt.reason = Some(reason.to_string());
                            let _ = write_receipt(&self.state_dir, &receipt);
                        }
                    }
                }
            }
            drop(self.waiter_lock.take());
            let _ = fs::remove_file(waiter_lock_path(&self.state_dir, &self.request_id));
            let _ = reconcile_on_disk(&self.state_dir, &self.lock_path, LockHolderProbe::ProbeFile);
            touch_wake(&self.state_dir);
        } else {
            drop(self.waiter_lock.take());
            let _ = fs::remove_file(waiter_lock_path(&self.state_dir, &self.request_id));
        }
    }
}

impl Drop for WaitingCleanup {
    fn drop(&mut self) {
        if self.active {
            self.cancel("interrupted");
        }
    }
}

/// Acquire one name, or return without running a command at the deadline.
pub fn acquire(
    request: &Request,
    cwd: &Path,
    change: &str,
    gate: &str,
) -> Result<(Option<Lease>, u64)> {
    let root = exclusive_root()?;
    let key = lock_key(&request.name);
    let (lock_path, state_dir) = ensure_state_layout(&root, &key, &request.name)?;
    let mut lock_file = open_regular_rw(&lock_path)?;

    let started = Instant::now();
    let deadline = started
        .checked_add(request.admission)
        .context("admission duration is too large")?;
    let arrival_ns = crate::verification_timing::monotonic_ns().unwrap_or(0);
    let admission_ms = request.admission.as_millis() as u64;
    let deadline_ns =
        arrival_ns.checked_add(u64::try_from(request.admission.as_nanos()).unwrap_or(u64::MAX));
    let arrived_at = rfc3339_now();
    let deadline_at = rfc3339_after(request.admission);
    let pid = std::process::id();
    let pid_start_ticks = proc_start_ticks(pid);
    let project = crate::gitio::primary_worktree(cwd)?.display().to_string();
    let request_id = format!("adm-{}", ulid::Ulid::new());

    let mut receipt = Receipt {
        schema: RECEIPT_SCHEMA.to_string(),
        request_id: request_id.clone(),
        name: request.name.clone(),
        role: request.role,
        arrival_seq: 0,
        arrival_ns,
        arrived_at,
        owner: OwnerIdentity {
            pid,
            pid_start_ticks,
            project,
            change: change.to_string(),
            gate: gate.to_string(),
        },
        state: State::Waiting,
        position: None,
        admission_ms,
        deadline_ns,
        deadline_at: deadline_at.clone(),
        waited_ms: 0,
        admitted_at: None,
        admitted_ns: None,
        finished_at: None,
        finished_ns: None,
        exit_code: None,
        reason: None,
    };

    // Fast path and atomic queue registration under `meta.lock`.
    let (admitted_immediately, initial_position, waiter_lock) = {
        let _meta = lock_meta_exclusive(&state_dir)?;
        let (existing, _) = reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
        receipt.arrival_seq = next_arrival_seq(&state_dir)?;
        let ahead = existing
            .iter()
            .filter(|other| other.state == State::Waiting)
            .count();

        let try_immediate = if ahead == 0 {
            // SAFETY: non-blocking flock borrows a descriptor `lock_file` owns.
            if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                true
            } else {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::WouldBlock {
                    return Err(error).context("cannot take exclusive lock");
                }
                false
            }
        } else {
            false
        };

        if try_immediate {
            let admitted_ns = crate::verification_timing::monotonic_ns();
            receipt.state = State::Admitted;
            receipt.position = Some(0);
            receipt.waited_ms = started.elapsed().as_millis() as u64;
            receipt.admitted_at = Some(rfc3339_now());
            receipt.admitted_ns = admitted_ns;
            write_lock_owner(&mut lock_file, &receipt)?;
            write_receipt(&state_dir, &receipt)?;
            let _ = reconcile_on_disk(
                &state_dir,
                &lock_path,
                LockHolderProbe::AcquiredBy(&receipt.request_id),
            )?;
            touch_wake(&state_dir);
            (true, 0usize, None)
        } else {
            let waiter_file = open_regular_rw(&waiter_lock_path(&state_dir, &receipt.request_id))?;
            // SAFETY: exclusive non-blocking flock on our brand-new per-waiter lock file.
            if unsafe { libc::flock(waiter_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("cannot acquire exclusive waiter liveness lock");
            }
            let pos = ahead + 1;
            receipt.state = State::Waiting;
            receipt.position = Some(pos);
            write_receipt(&state_dir, &receipt)?;
            touch_wake(&state_dir);
            (false, pos, Some(waiter_file))
        }
    };

    if admitted_immediately {
        crate::gitio::forget_answers();
        return Ok((
            Some(Lease {
                file: Some(lock_file),
                state_dir,
                lock_path,
                request_id,
                finished: false,
            }),
            receipt.waited_ms,
        ));
    }

    let mut cleanup = WaitingCleanup {
        state_dir: state_dir.clone(),
        lock_path: lock_path.clone(),
        request_id: request_id.clone(),
        waiter_lock,
        started,
        active: true,
    };

    // Arm inotify before inspecting queue state so no state transition can be missed.
    let watch = WatchSet::arm(&state_dir, &lock_path)?;
    let initial_owner = read_lock_owner(&lock_path);
    emit_stderr_line(&format!(
        "waiting for exclusive {:?} (request {}, role {}, position {}, deadline {}): {}",
        request.name,
        receipt.request_id,
        receipt.role.as_str(),
        initial_position,
        receipt.deadline_at,
        format_holder_summary(initial_owner.as_ref()),
    ));

    let mut last_announced: (usize, Option<String>) = (
        initial_position,
        initial_owner
            .as_ref()
            .and_then(|owner| owner.request_id.clone()),
    );
    let mut lock_waiter: Option<WaiterChild> = None;

    loop {
        // Drain queued notifications BEFORE checking state under `meta.lock`.
        watch.drain();

        let (position, acquired_now) = {
            let _meta = lock_meta_exclusive(&state_dir)?;
            let (all, _) = reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
            let pos = all
                .iter()
                .find(|r| r.request_id == receipt.request_id)
                .and_then(|r| r.position)
                .unwrap_or(1);

            let acquired = if pos == 1 {
                // SAFETY: non-blocking flock check on our own lock file descriptor.
                if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0
                {
                    true
                } else {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::WouldBlock {
                        return Err(error).context("cannot take exclusive lock");
                    }
                    false
                }
            } else {
                false
            };

            if acquired {
                let waited_ms = started.elapsed().as_millis() as u64;
                let admitted_ns = crate::verification_timing::monotonic_ns();
                receipt.state = State::Admitted;
                receipt.position = Some(0);
                receipt.waited_ms = waited_ms;
                receipt.admitted_at = Some(rfc3339_now());
                receipt.admitted_ns = admitted_ns;
                write_lock_owner(&mut lock_file, &receipt)?;
                write_receipt(&state_dir, &receipt)?;
                cleanup.disarm();
                let _ = reconcile_on_disk(
                    &state_dir,
                    &lock_path,
                    LockHolderProbe::AcquiredBy(&receipt.request_id),
                )?;
                touch_wake(&state_dir);
                (0usize, true)
            } else {
                (pos, false)
            }
        };

        if acquired_now {
            drop(lock_waiter);
            crate::gitio::forget_answers();
            emit_stderr_line(&format!(
                "exclusive {:?} (request {}): admitted after {:.3}s",
                request.name,
                receipt.request_id,
                receipt.waited_ms as f64 / 1000.0
            ));
            return Ok((
                Some(Lease {
                    file: Some(lock_file),
                    state_dir,
                    lock_path,
                    request_id,
                    finished: false,
                }),
                receipt.waited_ms,
            ));
        }

        // Emit flushed progress whenever our queue position or the holder changes.
        let holder_owner = read_lock_owner(&lock_path);
        let current_state = (
            position,
            holder_owner
                .as_ref()
                .and_then(|owner| owner.request_id.clone()),
        );
        if current_state != last_announced {
            emit_stderr_line(&format!(
                "exclusive {:?} (request {}): position {}, deadline {} ({})",
                request.name,
                receipt.request_id,
                position,
                receipt.deadline_at,
                format_holder_summary(holder_owner.as_ref()),
            ));
            last_announced = current_state;
        }

        if Instant::now() >= deadline {
            drop(lock_waiter);
            // Drop lock_file before marking expired so a racing waiter cannot retain flock.
            drop(lock_file);
            let waited_ms = started.elapsed().as_millis() as u64;
            let _meta = lock_meta_exclusive(&state_dir)?;
            receipt.state = State::Expired;
            receipt.position = None;
            receipt.waited_ms = waited_ms;
            receipt.finished_at = Some(rfc3339_now());
            receipt.finished_ns = crate::verification_timing::monotonic_ns();
            receipt.exit_code = Some(crate::model::NOT_ADMITTED_EXIT);
            receipt.reason = Some("admission-expired".to_string());
            write_receipt(&state_dir, &receipt)?;
            cleanup.disarm();
            let _ = reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile);
            touch_wake(&state_dir);
            emit_stderr_line(&format!(
                "exclusive {:?} (request {}): not-admitted after {:.3}s (exit {})",
                request.name,
                receipt.request_id,
                waited_ms as f64 / 1000.0,
                crate::model::NOT_ADMITTED_EXIT
            ));
            return Ok((None, waited_ms));
        }

        // Only position 1 arms the blocking kernel flock waiter so FIFO order holds.
        if position == 1 && lock_waiter.is_none() {
            lock_waiter = Some(WaiterChild::spawn(lock_file.as_raw_fd())?);
        } else if position > 1 && lock_waiter.is_some() {
            lock_waiter = None;
        }

        let lock_pipe_fd = match &lock_waiter {
            Some(waiter) => Some(waiter.pipe_fd()?),
            None => None,
        };

        match poll_event_or_lock(watch.as_raw_fd(), lock_pipe_fd, deadline)? {
            PollOutcome::LockReady => {
                if let Some(mut waiter) = lock_waiter.take() {
                    waiter.wait_success()?;
                }
                // Our open file description now holds the exclusive flock.
                let waited_ms = started.elapsed().as_millis() as u64;
                let admitted_ns = crate::verification_timing::monotonic_ns();
                let _meta = lock_meta_exclusive(&state_dir)?;
                receipt.state = State::Admitted;
                receipt.position = Some(0);
                receipt.waited_ms = waited_ms;
                receipt.admitted_at = Some(rfc3339_now());
                receipt.admitted_ns = admitted_ns;
                write_lock_owner(&mut lock_file, &receipt)?;
                write_receipt(&state_dir, &receipt)?;
                cleanup.disarm();
                let _ = reconcile_on_disk(
                    &state_dir,
                    &lock_path,
                    LockHolderProbe::AcquiredBy(&receipt.request_id),
                )?;
                touch_wake(&state_dir);
                crate::gitio::forget_answers();
                emit_stderr_line(&format!(
                    "exclusive {:?} (request {}): admitted after {:.3}s",
                    request.name,
                    receipt.request_id,
                    waited_ms as f64 / 1000.0
                ));
                return Ok((
                    Some(Lease {
                        file: Some(lock_file),
                        state_dir,
                        lock_path,
                        request_id,
                        finished: false,
                    }),
                    waited_ms,
                ));
            }
            PollOutcome::StateChanged | PollOutcome::Timeout => {}
        }
    }
}

/// Strictly read-only inspection of one named exclusive admission resource.
pub fn inspect(name: &str) -> Result<LockStatus> {
    let root = exclusive_root()?;
    let key = lock_key(name);
    inspect_key(&root, &key, Some(name))
}

/// Strictly read-only inspection of every exclusive admission resource under
/// the active account/sandbox exclusive namespace.
pub fn inspect_all() -> Result<Vec<LockStatus>> {
    let root = exclusive_root()?;
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut keys = BTreeMap::<String, ()>::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some(key) = name.strip_suffix(".lock") {
            keys.insert(key.to_string(), ());
        } else if let Some(key) = name.strip_suffix(".d") {
            keys.insert(key.to_string(), ());
        }
    }
    let mut results = Vec::new();
    for key in keys.into_keys() {
        results.push(inspect_key(&root, &key, None)?);
    }
    results.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.key.cmp(&b.key)));
    Ok(results)
}

/// Strictly read-only lookup of a single durable admission receipt by lock name
/// and request ID.
#[allow(dead_code)]
pub fn inspect_receipt(name: &str, request_id: &str) -> Result<Option<Receipt>> {
    let status = inspect(name)?;
    if let Some(holder) = status.holder {
        if holder.request_id == request_id {
            return Ok(Some(holder));
        }
    }
    if let Some(waiter) = status
        .waiters
        .into_iter()
        .find(|receipt| receipt.request_id == request_id)
    {
        return Ok(Some(waiter));
    }
    Ok(status
        .recent
        .into_iter()
        .find(|receipt| receipt.request_id == request_id))
}

fn inspect_key(root: &Path, key: &str, known_name: Option<&str>) -> Result<LockStatus> {
    let lock_path = lock_path_for(root, key);
    let state_dir = state_dir_for(root, key);
    let _shared_meta = if state_dir.is_dir() {
        lock_meta_shared_if_exists(&state_dir)?
    } else {
        None
    };

    let held = probe_lock_held(&lock_path);
    let lock_owner = read_lock_owner(&lock_path);
    let raw_receipts = if state_dir.is_dir() {
        read_all_receipts(&state_dir)?
    } else {
        Vec::new()
    };

    let name = known_name
        .map(str::to_owned)
        .or_else(|| {
            open_existing_regular_ro(&name_path(&state_dir))
                .ok()
                .flatten()
                .and_then(|mut file| {
                    let mut text = String::new();
                    file.read_to_string(&mut text).ok()?;
                    let trimmed = text.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                })
        })
        .or_else(|| lock_owner.as_ref().and_then(|owner| owner.name.clone()))
        .or_else(|| raw_receipts.last().map(|receipt| receipt.name.clone()))
        .unwrap_or_else(|| key.to_string());

    let now_ns = crate::verification_timing::monotonic_ns();
    let active_holder_id = if held {
        lock_owner
            .as_ref()
            .and_then(|owner| owner.request_id.clone())
    } else {
        None
    };

    let mut holder: Option<Receipt> = None;
    let mut waiters: Vec<Receipt> = Vec::new();
    let mut recent: Vec<Receipt> = Vec::new();

    for mut receipt in raw_receipts {
        match receipt.state {
            State::Admitted => {
                if held && active_holder_id.as_deref() == Some(receipt.request_id.as_str()) {
                    receipt.position = Some(0);
                    holder = Some(receipt);
                } else {
                    // Holder exited before receipt finalized; report accurately without mutating disk.
                    receipt.state = State::Finished;
                    receipt.position = None;
                    recent.push(receipt);
                }
            }
            State::Waiting => {
                if is_waiter_alive(&state_dir, &receipt) {
                    receipt.waited_ms = waited_ms_since(receipt.arrival_ns, now_ns);
                    waiters.push(receipt);
                } else {
                    receipt.state = State::Cancelled;
                    receipt.position = None;
                    receipt.waited_ms = waited_ms_since(receipt.arrival_ns, now_ns);
                    receipt.reason = Some("interrupted-waiter".to_string());
                    recent.push(receipt);
                }
            }
            State::Expired | State::Cancelled | State::Finished => {
                receipt.position = None;
                recent.push(receipt);
            }
        }
    }

    waiters.sort_by_key(|receipt| (receipt.arrival_seq, receipt.arrival_ns));
    for (idx, waiter) in waiters.iter_mut().enumerate() {
        waiter.position = Some(idx + 1);
    }

    // If held by an external or legacy holder with owner JSON but no receipt, synthesize a holder view.
    if held && holder.is_none() {
        if let Some(owner) = &lock_owner {
            holder = Some(Receipt {
                schema: RECEIPT_SCHEMA.to_string(),
                request_id: owner
                    .request_id
                    .clone()
                    .unwrap_or_else(|| "external".to_string()),
                name: name.clone(),
                role: owner.role.unwrap_or(Role::Implementation),
                arrival_seq: 0,
                arrival_ns: owner.started_ns.unwrap_or(0),
                arrived_at: String::new(),
                owner: OwnerIdentity {
                    pid: owner.pid.unwrap_or(0),
                    pid_start_ticks: owner.pid_start_ticks,
                    project: owner.project.clone(),
                    change: owner.change.clone(),
                    gate: owner.gate.clone(),
                },
                state: State::Admitted,
                position: Some(0),
                admission_ms: 0,
                deadline_ns: None,
                deadline_at: String::new(),
                waited_ms: 0,
                admitted_at: None,
                admitted_ns: owner.started_ns,
                finished_at: None,
                finished_ns: None,
                exit_code: None,
                reason: None,
            });
        }
    }

    let held_ms = if held {
        holder
            .as_ref()
            .and_then(|receipt| receipt.admitted_ns)
            .or_else(|| lock_owner.as_ref().and_then(|owner| owner.started_ns))
            .zip(now_ns)
            .map(|(start, end)| end.saturating_sub(start) / 1_000_000)
    } else {
        None
    };

    recent.sort_by_key(|receipt| std::cmp::Reverse((receipt.arrival_seq, receipt.arrival_ns)));

    Ok(LockStatus {
        name,
        key: key.to_string(),
        held,
        held_ms,
        holder,
        waiters,
        recent,
    })
}

/// Wait for an exclusive flock on the caller's open file description.
/// On timeout the caller must drop the file: the waiter may have acquired
/// the lock just before it was stopped.
pub(crate) fn wait_for_lock(file: &File, deadline: Instant) -> Result<bool> {
    let mut waiter = WaiterChild::spawn(file.as_raw_fd())?;
    let ready_fd = waiter.pipe_fd()?;
    if !wait_readable(
        ready_fd,
        Some(deadline.saturating_duration_since(Instant::now())),
    )? {
        return Ok(false);
    }
    waiter.wait_success()?;
    Ok(true)
}

/// Wait for pipe data or EOF, with no recurring wakeup.
pub(crate) fn wait_readable(fd: i32, timeout: Option<Duration>) -> std::io::Result<bool> {
    let deadline = timeout
        .map(|timeout| {
            Instant::now().checked_add(timeout).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "admission duration is too large",
                )
            })
        })
        .transpose()?;
    loop {
        let mut ready = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let milliseconds = deadline
            .map(|deadline| {
                let remaining = deadline.saturating_duration_since(Instant::now());
                remaining
                    .as_millis()
                    .saturating_add(u128::from(
                        !remaining.subsec_nanos().is_multiple_of(1_000_000),
                    ))
                    .min(i32::MAX as u128) as i32
            })
            .unwrap_or(-1);
        // SAFETY: poll borrows one initialized pollfd.
        let result = unsafe { libc::poll(&mut ready, 1, milliseconds) };
        if result > 0 {
            return Ok(true);
        }
        if result == 0 {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(false);
            }
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
        crate::interruption::check().map_err(std::io::Error::other)?;
    }
}

/// Internal exec entry point: the parent owns the same open file description.
pub fn waiter_main() -> ! {
    let Some(fd) = std::env::args()
        .nth(2)
        .and_then(|raw| raw.parse::<i32>().ok())
    else {
        std::process::exit(2);
    };
    loop {
        // SAFETY: the parent explicitly inherited this lock descriptor.
        if unsafe { libc::flock(fd, libc::LOCK_EX) } == 0 {
            std::process::exit(0);
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_start_ticks_resolves_current_process_and_rejects_recycled_mismatch() {
        let pid = std::process::id();
        let ticks = proc_start_ticks(pid).expect("current process has /proc/<pid>/stat starttime");
        assert!(is_process_alive(pid, Some(ticks)));
        assert!(!is_process_alive(pid, Some(ticks.wrapping_add(1))));
        assert!(!is_process_alive(u32::MAX, None));
    }

    #[test]
    fn interrupted_waiter_is_recovered_when_waiter_lock_is_unlocked() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        let name = "unit-recover";
        let key = lock_key(name);
        let (lock_path, state_dir) = ensure_state_layout(&root, &key, name).unwrap();
        let _lock = open_regular_rw(&lock_path).unwrap();

        // Write a dead waiter receipt whose waiter lock file exists but is NOT held.
        let dead_id = "adm-dead-waiter";
        let _unlocked = open_regular_rw(&waiter_lock_path(&state_dir, dead_id)).unwrap();
        drop(_unlocked);
        let dead_receipt = Receipt {
            schema: RECEIPT_SCHEMA.to_string(),
            request_id: dead_id.to_string(),
            name: name.to_string(),
            role: Role::Implementation,
            arrival_seq: 1,
            arrival_ns: 1,
            arrived_at: rfc3339_now(),
            owner: OwnerIdentity {
                pid: std::process::id(),
                pid_start_ticks: proc_start_ticks(std::process::id()),
                project: "/tmp/proj".to_string(),
                change: "dead".to_string(),
                gate: "unit".to_string(),
            },
            state: State::Waiting,
            position: Some(1),
            admission_ms: 5000,
            deadline_ns: None,
            deadline_at: rfc3339_after(Duration::from_secs(5)),
            waited_ms: 0,
            admitted_at: None,
            admitted_ns: None,
            finished_at: None,
            finished_ns: None,
            exit_code: None,
            reason: None,
        };
        write_receipt(&state_dir, &dead_receipt).unwrap();

        // Write a live waiter receipt holding its waiter lock file.
        let live_id = "adm-live-waiter";
        let live_lock = open_regular_rw(&waiter_lock_path(&state_dir, live_id)).unwrap();
        assert_eq!(
            unsafe { libc::flock(live_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let live_receipt = Receipt {
            request_id: live_id.to_string(),
            arrival_seq: 2,
            position: Some(2),
            ..dead_receipt.clone()
        };
        write_receipt(&state_dir, &live_receipt).unwrap();

        let (reconciled, mutated) =
            reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile).unwrap();
        assert!(mutated);
        let dead = reconciled.iter().find(|r| r.request_id == dead_id).unwrap();
        assert_eq!(dead.state, State::Cancelled);
        assert_eq!(dead.reason.as_deref(), Some("interrupted-waiter"));
        assert_eq!(dead.position, None);
        assert!(!waiter_lock_path(&state_dir, dead_id).exists());

        let live = reconciled.iter().find(|r| r.request_id == live_id).unwrap();
        assert_eq!(live.state, State::Waiting);
        assert_eq!(live.position, Some(1));
        drop(live_lock);
    }

    #[test]
    fn symlinked_state_dir_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        fs::create_dir_all(&root).unwrap();
        let decoy = temp.path().join("decoy");
        fs::create_dir_all(&decoy).unwrap();
        let key = lock_key("sym-test");
        std::os::unix::fs::symlink(&decoy, state_dir_for(&root, &key)).unwrap();
        let err = ensure_state_layout(&root, &key, "sym-test").unwrap_err();
        assert!(
            err.to_string().contains("must be a real directory"),
            "{err:#}"
        );
    }
}
