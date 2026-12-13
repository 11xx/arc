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
pub const MAX_PRIORITY_BYPASSES: u32 = 2;
pub const ENV_TOKEN_FILE: &str = "ARC_ADMISSION_TOKEN_FILE";
pub const ENV_REBIND_FILE: &str = "ARC_ADMISSION_REBIND_FILE";
pub const ENV_REBIND_MODE: &str = "ARC_ADMISSION_REBIND_MODE";
const RECENT_RECEIPT_LIMIT: usize = 64;

/// An exclusive admission request was explicitly cancelled or superseded before
/// completion. Callers must treat this as an aborted run and never record a
/// passing verification receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cancelled {
    pub name: String,
    pub request_id: String,
    pub reason: String,
}

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "exclusive admission {:?} (request {}) was cancelled ({}); no passing result was recorded",
            self.name, self.request_id, self.reason
        )
    }
}

impl std::error::Error for Cancelled {}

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

    pub fn priority_rank(self) -> u8 {
        match self {
            Self::Landing => 0,
            Self::Acceptance => 1,
            Self::Implementation => 2,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HolderProcess {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_start_ticks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_pgid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_start_ticks: Option<u64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_bypass: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anti_starvation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership_token_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_process: Option<HolderProcess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_requested: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_requested_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebound_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebound_to: Option<String>,
}

/// Private capability written only to the owning caller (never stored in public
/// admission receipts or queue views).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnershipTicket {
    pub schema: String,
    pub request_id: String,
    pub name: String,
    pub ownership_token: String,
    pub work_key: String,
    pub role: Role,
    pub arrival_seq: u64,
    pub owner: OwnerIdentity,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RebindMode {
    /// Refuse rebind unless owner, resource, work fingerprint, role, and token all match.
    #[default]
    RequireEquivalent,
    /// Preserve place when equivalent; if work or priority changed (with valid token and owner),
    /// require fresh admission with a new arrival sequence instead of inheriting the old place.
    FreshOnChange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebindToken {
    pub request_id: String,
    pub ownership_token: String,
    #[serde(default)]
    pub mode: RebindMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CancelOutcome {
    Cancelled,
    Cancelling,
    AlreadyCancelled,
    AlreadyCancelling,
}

impl CancelOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Cancelling => "cancelling",
            Self::AlreadyCancelled => "already-cancelled",
            Self::AlreadyCancelling => "already-cancelling",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CancelOptions {
    pub project: Option<String>,
    pub reason: Option<String>,
    pub wait: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelReport {
    pub name: String,
    pub request_id: String,
    pub outcome: CancelOutcome,
    pub state: State,
    pub held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signalled_pgid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub receipt: Receipt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairnessStatus {
    pub consecutive_priority_bypasses: u32,
    pub max_priority_bypasses: u32,
    pub anti_starvation_due: bool,
    pub total_priority_bypasses: u64,
    pub total_anti_starvation_grants: u64,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fairness: Option<FairnessStatus>,
}

#[derive(Clone)]
pub struct Request {
    pub name: String,
    pub admission: Duration,
    pub role: Role,
    pub work_key: Option<String>,
    pub rebind: Option<RebindToken>,
    pub token_file: Option<PathBuf>,
}

impl Request {
    pub fn for_gate(gate: &crate::gates::Gate) -> Option<Self> {
        gate.exclusive.as_ref().map(|name| Self {
            name: name.clone(),
            admission: gate.admission.unwrap_or(Duration::from_secs(60)),
            role: Role::Implementation,
            work_key: Some(crate::gates::declaration_identity(gate)),
            rebind: None,
            token_file: None,
        })
    }

    pub fn with_role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    #[allow(dead_code)]
    pub fn with_work_key(mut self, work_key: impl Into<String>) -> Self {
        self.work_key = Some(work_key.into());
        self
    }

    #[allow(dead_code)]
    pub fn with_rebind(mut self, rebind: RebindToken) -> Self {
        self.rebind = Some(rebind);
        self
    }

    #[allow(dead_code)]
    pub fn with_token_file(mut self, path: PathBuf) -> Self {
        self.token_file = Some(path);
        self
    }
}

/// Active exclusive admission lease. Dropping it releases the lock and records
/// the durable `finished` (or `cancelled` if cancel was requested) transition
/// unless ownership was transferred to the command holder via
/// [`Lease::into_finish_handle`].
pub struct Lease {
    file: Option<File>,
    state_dir: PathBuf,
    lock_path: PathBuf,
    name: String,
    request_id: String,
    ownership_token: String,
    work_key: String,
    arrival_seq: u64,
    finished: bool,
}

impl Lease {
    pub(crate) fn as_raw_fd(&self) -> RawFd {
        self.file
            .as_ref()
            .expect("active exclusive lease retains its lock file")
            .as_raw_fd()
    }

    #[allow(dead_code)]
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    #[allow(dead_code)]
    pub fn ownership_token(&self) -> &str {
        &self.ownership_token
    }

    #[allow(dead_code)]
    pub fn work_key(&self) -> &str {
        &self.work_key
    }

    #[allow(dead_code)]
    pub fn arrival_seq(&self) -> u64 {
        self.arrival_seq
    }

    /// Authoritatively check whether this lease has been cancelled before launch.
    pub(crate) fn check_cancelled(&self) -> std::result::Result<(), Cancelled> {
        check_receipt_cancelled(&self.state_dir, &self.name, &self.request_id)
    }

    /// Release the parent's copy of the lock descriptor after a child holder
    /// process has inherited it, recording the holder's verified PID and start
    /// ticks and returning a handle that finalizes the durable receipt once
    /// that holder exits.
    pub(crate) fn into_finish_handle(
        mut self,
        holder_pid: Option<u32>,
        holder_start_ticks: Option<u64>,
    ) -> FinishHandle {
        self.finished = true;
        if holder_pid.is_some() {
            let _ = record_holder_process(
                &self.state_dir,
                &self.request_id,
                holder_pid,
                holder_start_ticks,
                None,
                None,
            );
        }
        drop(self.file.take());
        FinishHandle {
            state_dir: self.state_dir.clone(),
            lock_path: self.lock_path.clone(),
            name: self.name.clone(),
            request_id: self.request_id.clone(),
            command_pgid_recorded: false,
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
        release_flock(self.file.take());
        let _ = mark_finished(&self.state_dir, &self.lock_path, &self.request_id);
    }
}

/// Lightweight cloneable handle for checking whether an active admission
/// request was cancelled, retained across holder stop/reap handoffs.
#[derive(Clone)]
pub(crate) struct CancelCheck {
    state_dir: PathBuf,
    name: String,
    request_id: String,
}

impl CancelCheck {
    pub(crate) fn is_cancelled_fast(&self) -> bool {
        cancel_marker_path(&self.state_dir, &self.request_id).exists()
    }

    pub(crate) fn check_cancelled(&self) -> std::result::Result<(), Cancelled> {
        check_receipt_cancelled(&self.state_dir, &self.name, &self.request_id)
    }
}

/// Finalizes a durable admission receipt after the command holder owning the
/// inherited exclusive lock descriptor has exited.
pub(crate) struct FinishHandle {
    state_dir: PathBuf,
    lock_path: PathBuf,
    name: String,
    request_id: String,
    command_pgid_recorded: bool,
    done: bool,
}

impl FinishHandle {
    pub(crate) fn cancel_check(&self) -> CancelCheck {
        CancelCheck {
            state_dir: self.state_dir.clone(),
            name: self.name.clone(),
            request_id: self.request_id.clone(),
        }
    }

    pub(crate) fn record_command_pgid(&mut self, pgid: u32, start_ticks: Option<u64>) {
        if self.command_pgid_recorded {
            return;
        }
        self.command_pgid_recorded = true;
        let _ = record_holder_process(
            &self.state_dir,
            &self.request_id,
            None,
            None,
            Some(pgid),
            start_ticks,
        );
    }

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
            &cancels_dir(state_dir),
            libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE | libc::IN_DONT_FOLLOW,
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

fn cancels_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("cancels")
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

fn fairness_path(state_dir: &Path) -> PathBuf {
    state_dir.join("fairness.json")
}

fn waiter_lock_path(state_dir: &Path, request_id: &str) -> PathBuf {
    waiters_dir(state_dir).join(format!("{request_id}.lock"))
}

fn cancel_marker_path(state_dir: &Path, request_id: &str) -> PathBuf {
    cancels_dir(state_dir).join(format!("{request_id}.cancel"))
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
    ensure_safe_dir(&cancels_dir(&state_dir))?;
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

fn release_flock(file: Option<File>) {
    if let Some(file) = file {
        // Explicitly unlock the open file description before closing so a
        // concurrent thread between fork() and exec() cannot keep the flock
        // held until exec closes O_CLOEXEC descriptors.
        let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        drop(file);
    }
}

struct MetaLock(File);

impl Drop for MetaLock {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn lock_meta_exclusive(state_dir: &Path) -> Result<MetaLock> {
    let file = open_regular_rw(&meta_lock_path(state_dir))?;
    loop {
        // SAFETY: flock borrows a descriptor owned by `file`.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(MetaLock(file));
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error).context("cannot acquire exclusive metadata lock");
        }
    }
}

fn lock_meta_shared_if_exists(state_dir: &Path) -> Result<Option<MetaLock>> {
    let Some(file) = open_existing_regular_ro(&meta_lock_path(state_dir))? else {
        return Ok(None);
    };
    loop {
        // SAFETY: flock(LOCK_SH) works on O_RDONLY descriptors on Linux.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) } == 0 {
            return Ok(Some(MetaLock(file)));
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

fn default_max_priority_bypasses() -> u32 {
    MAX_PRIORITY_BYPASSES
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FairnessState {
    #[serde(default)]
    consecutive_priority_bypasses: u32,
    #[serde(default = "default_max_priority_bypasses")]
    max_priority_bypasses: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_bypass_arrival_seq: Option<u64>,
    #[serde(default)]
    total_priority_bypasses: u64,
    #[serde(default)]
    total_anti_starvation_grants: u64,
}

impl Default for FairnessState {
    fn default() -> Self {
        Self {
            consecutive_priority_bypasses: 0,
            max_priority_bypasses: MAX_PRIORITY_BYPASSES,
            last_bypass_arrival_seq: None,
            total_priority_bypasses: 0,
            total_anti_starvation_grants: 0,
        }
    }
}

impl FairnessState {
    fn status(&self) -> FairnessStatus {
        let bound = self.max_priority_bypasses.max(1);
        FairnessStatus {
            consecutive_priority_bypasses: self.consecutive_priority_bypasses,
            max_priority_bypasses: bound,
            anti_starvation_due: self.consecutive_priority_bypasses >= bound,
            total_priority_bypasses: self.total_priority_bypasses,
            total_anti_starvation_grants: self.total_anti_starvation_grants,
        }
    }
}

fn read_fairness_state(state_dir: &Path) -> FairnessState {
    let Ok(Some(file)) = open_existing_regular_ro(&fairness_path(state_dir)) else {
        return FairnessState::default();
    };
    let mut bytes = Vec::new();
    if file.take(16384).read_to_end(&mut bytes).is_err() {
        return FairnessState::default();
    }
    let mut state = serde_json::from_slice::<FairnessState>(&bytes).unwrap_or_default();
    if state.max_priority_bypasses == 0 {
        state.max_priority_bypasses = MAX_PRIORITY_BYPASSES;
    }
    state
}

fn write_fairness_state(state_dir: &Path, fairness: &FairnessState) -> Result<()> {
    let bytes = serde_json::to_vec(fairness)?;
    write_atomic_file(&fairness_path(state_dir), &bytes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScheduleEntry {
    index: usize,
    role: Role,
    arrival_seq: u64,
    request_id: String,
}

impl ScheduleEntry {
    fn from_receipt(index: usize, receipt: &Receipt) -> Self {
        Self {
            index,
            role: receipt.role,
            arrival_seq: receipt.arrival_seq,
            request_id: receipt.request_id.clone(),
        }
    }
}

fn arrival_order(a: &ScheduleEntry, b: &ScheduleEntry) -> std::cmp::Ordering {
    a.arrival_seq
        .cmp(&b.arrival_seq)
        .then_with(|| a.request_id.cmp(&b.request_id))
}

fn priority_order(a: &ScheduleEntry, b: &ScheduleEntry) -> std::cmp::Ordering {
    a.role
        .priority_rank()
        .cmp(&b.role.priority_rank())
        .then_with(|| arrival_order(a, b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelectedTurn {
    index: usize,
    priority_bypass: bool,
    anti_starvation: bool,
}

/// Select the next eligible waiter under role priority (`landing > acceptance >
/// implementation`, FIFO within class) with the two-turn anti-starvation bound.
fn select_next_turn(
    remaining: &[ScheduleEntry],
    consecutive_priority_bypasses: u32,
    max_priority_bypasses: u32,
) -> Option<(usize, SelectedTurn)> {
    if remaining.is_empty() {
        return None;
    }
    let (oldest_pos, oldest) = remaining
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| arrival_order(a, b))?;
    let (highest_pos, highest) = remaining
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| priority_order(a, b))?;

    let bound = max_priority_bypasses.max(1);
    if consecutive_priority_bypasses >= bound {
        let anti_starvation = highest.role.priority_rank() < oldest.role.priority_rank();
        Some((
            oldest_pos,
            SelectedTurn {
                index: oldest.index,
                priority_bypass: false,
                anti_starvation,
            },
        ))
    } else {
        let priority_bypass = arrival_order(highest, oldest) == std::cmp::Ordering::Greater;
        Some((
            highest_pos,
            SelectedTurn {
                index: highest.index,
                priority_bypass,
                anti_starvation: false,
            },
        ))
    }
}

/// Project the full next-to-admit schedule for all live waiters from the
/// current consecutive bypass counter.
fn compute_schedule(
    entries: &[ScheduleEntry],
    initial_bypasses: u32,
    max_priority_bypasses: u32,
) -> Vec<SelectedTurn> {
    let mut remaining: Vec<ScheduleEntry> = entries.to_vec();
    let mut bypasses = initial_bypasses;
    let mut ordered = Vec::with_capacity(entries.len());

    while let Some((vec_pos, turn)) = select_next_turn(&remaining, bypasses, max_priority_bypasses)
    {
        remaining.remove(vec_pos);
        if remaining.is_empty() {
            bypasses = 0;
        } else if turn.priority_bypass {
            bypasses = bypasses.saturating_add(1);
        } else {
            bypasses = 0;
        }
        ordered.push(turn);
    }

    ordered
}

/// Reset consecutive priority bypass state if no live waiter was bypassed by
/// the most recent priority admission (for example after the queue empties or a
/// bypassed waiter exits).
fn normalize_fairness(fairness: &mut FairnessState, live_waiters: &[&Receipt]) -> bool {
    let mut changed = false;
    if fairness.max_priority_bypasses == 0 {
        fairness.max_priority_bypasses = MAX_PRIORITY_BYPASSES;
        changed = true;
    }
    if fairness.consecutive_priority_bypasses > 0 {
        let oldest_seq = live_waiters.iter().map(|r| r.arrival_seq).min();
        let still_has_bypassed_waiter = match (oldest_seq, fairness.last_bypass_arrival_seq) {
            (Some(oldest), Some(last_bypass)) => oldest <= last_bypass,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if !still_has_bypassed_waiter {
            fairness.consecutive_priority_bypasses = 0;
            fairness.last_bypass_arrival_seq = None;
            changed = true;
        }
    }
    changed
}

fn apply_admission_fairness(
    fairness: &mut FairnessState,
    admitted: &mut Receipt,
    other_waiters: &mut [&mut Receipt],
) {
    let bound = fairness.max_priority_bypasses.max(1);
    let admitted_entry = ScheduleEntry::from_receipt(0, admitted);
    let mut bypassed_any_older = false;
    let mut higher_priority_waited = false;

    for other in other_waiters.iter_mut() {
        let other_entry = ScheduleEntry::from_receipt(0, other);
        if arrival_order(&admitted_entry, &other_entry) == std::cmp::Ordering::Greater {
            bypassed_any_older = true;
            other.bypass_count = Some(other.bypass_count.unwrap_or(0).saturating_add(1));
        }
        if other.role.priority_rank() < admitted.role.priority_rank() {
            higher_priority_waited = true;
        }
    }

    if bypassed_any_older {
        fairness.consecutive_priority_bypasses =
            fairness.consecutive_priority_bypasses.saturating_add(1);
        fairness.last_bypass_arrival_seq = Some(admitted.arrival_seq);
        fairness.total_priority_bypasses = fairness.total_priority_bypasses.saturating_add(1);
        admitted.priority_bypass = Some(true);
        admitted.anti_starvation = None;
    } else {
        let was_anti_starvation =
            fairness.consecutive_priority_bypasses >= bound && higher_priority_waited;
        if was_anti_starvation {
            fairness.total_anti_starvation_grants =
                fairness.total_anti_starvation_grants.saturating_add(1);
            admitted.anti_starvation = Some(true);
        } else {
            admitted.anti_starvation = None;
        }
        admitted.priority_bypass = None;
        fairness.consecutive_priority_bypasses = 0;
        fairness.last_bypass_arrival_seq = None;
    }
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
    receipts.sort_by(|a, b| {
        a.arrival_seq
            .cmp(&b.arrival_seq)
            .then_with(|| a.request_id.cmp(&b.request_id))
    });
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

/// Parsed Linux `/proc/<pid>/stat` identity fields used to verify process
/// liveness, process-group leadership, and recycled-PID protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcStat {
    pub state: char,
    pub ppid: i32,
    pub pgrp: i32,
    pub start_ticks: u64,
}

pub(crate) fn read_proc_stat(pid: u32) -> Option<ProcStat> {
    let contents = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let comm_end = contents.rfind(')')?;
    let after_comm = contents.get(comm_end + 1..)?;
    let mut fields = after_comm.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse::<i32>().ok()?;
    let pgrp = fields.next()?.parse::<i32>().ok()?;
    // After consuming indices 0..=2 (fields 3..=5), field 22 (`starttime`) is index 19 (16 further).
    let start_ticks = fields.nth(16)?.parse::<u64>().ok()?;
    Some(ProcStat {
        state,
        ppid,
        pgrp,
        start_ticks,
    })
}

/// Read field 22 (`starttime` in clock ticks since boot) from `/proc/<pid>/stat`.
pub(crate) fn proc_start_ticks(pid: u32) -> Option<u64> {
    read_proc_stat(pid).map(|stat| stat.start_ticks)
}

fn generate_ownership_token() -> Result<String> {
    let mut bytes = [0_u8; 32];
    let mut offset = 0usize;
    while offset < bytes.len() {
        // SAFETY: `getrandom` fills the remaining slice of `bytes` from the kernel CSPRNG.
        let n = unsafe {
            libc::getrandom(bytes[offset..].as_mut_ptr().cast(), bytes.len() - offset, 0)
        };
        if n > 0 {
            offset += n as usize;
            continue;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err).context("cannot generate exclusive ownership token");
    }
    Ok(format!("tok-{}", hex::encode(bytes)))
}

pub(crate) fn hash_ownership_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn verify_ownership_token(receipt: &Receipt, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let Some(expected) = receipt.ownership_token_hash.as_deref() else {
        return false;
    };
    let actual = hash_ownership_token(token);
    constant_time_eq(actual.as_bytes(), expected.as_bytes())
}

fn default_work_key(project: &str, change: &str, gate: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"arc-exclusive-work-default/1\0");
    digest.update(project.as_bytes());
    digest.update([0]);
    digest.update(change.as_bytes());
    digest.update([0]);
    digest.update(gate.as_bytes());
    hex::encode(digest.finalize())
}

fn write_cancel_marker(state_dir: &Path, request_id: &str) {
    let dir = cancels_dir(state_dir);
    let _ = ensure_safe_dir(&dir);
    let _ = write_atomic_file(&cancel_marker_path(state_dir, request_id), b"1");
}

fn remove_cancel_marker(state_dir: &Path, request_id: &str) {
    let _ = fs::remove_file(cancel_marker_path(state_dir, request_id));
}

#[derive(Debug, PartialEq, Eq)]
enum ProcessVerify {
    AliveOwnedGroup { pgid: u32 },
    AliveMatchingPid,
    Gone,
    Mismatch(String),
}

fn verify_owned_process_group(pgid: u32, expected_start_ticks: Option<u64>) -> ProcessVerify {
    let Some(recorded) = expected_start_ticks else {
        return ProcessVerify::Mismatch(format!(
            "pid {pgid} has no recorded start ticks; refusing to signal unverified process group"
        ));
    };
    let Some(stat) = read_proc_stat(pgid) else {
        return ProcessVerify::Gone;
    };
    if stat.start_ticks != recorded {
        return ProcessVerify::Mismatch(format!(
            "pid {pgid} start ticks mismatch (recorded {recorded}, live {}); refusing to signal recycled process",
            stat.start_ticks
        ));
    }
    if stat.pgrp != pgid as i32 {
        return ProcessVerify::Mismatch(format!(
            "pid {pgid} does not lead process group {pgid} (pgrp {}); refusing to signal",
            stat.pgrp
        ));
    }
    ProcessVerify::AliveOwnedGroup { pgid }
}

fn verify_live_pid(pid: u32, expected_start_ticks: Option<u64>) -> ProcessVerify {
    let Some(recorded) = expected_start_ticks else {
        return ProcessVerify::Mismatch(format!(
            "pid {pid} has no recorded start ticks; refusing to act on unverified process"
        ));
    };
    let Some(stat) = read_proc_stat(pid) else {
        return ProcessVerify::Gone;
    };
    if stat.start_ticks != recorded {
        return ProcessVerify::Mismatch(format!(
            "pid {pid} start ticks mismatch (recorded {recorded}, live {}); refusing to act on recycled process",
            stat.start_ticks
        ));
    }
    ProcessVerify::AliveMatchingPid
}

fn read_single_receipt(state_dir: &Path, request_id: &str) -> Option<Receipt> {
    let file = open_existing_regular_ro(&receipt_path(state_dir, request_id)).ok()??;
    let mut bytes = Vec::new();
    file.take(65536).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice::<Receipt>(&bytes).ok()
}

fn check_receipt_cancelled(
    state_dir: &Path,
    name: &str,
    request_id: &str,
) -> std::result::Result<(), Cancelled> {
    let Ok(_meta) = lock_meta_exclusive(state_dir) else {
        if cancel_marker_path(state_dir, request_id).exists() {
            return Err(Cancelled {
                name: name.to_string(),
                request_id: request_id.to_string(),
                reason: "cancelled".to_string(),
            });
        }
        return Ok(());
    };
    if let Some(receipt) = read_single_receipt(state_dir, request_id) {
        if receipt.state == State::Cancelled || receipt.cancel_requested == Some(true) {
            return Err(Cancelled {
                name: name.to_string(),
                request_id: request_id.to_string(),
                reason: receipt.reason.unwrap_or_else(|| "cancelled".to_string()),
            });
        }
    }
    Ok(())
}

fn record_holder_process(
    state_dir: &Path,
    request_id: &str,
    holder_pid: Option<u32>,
    holder_start_ticks: Option<u64>,
    command_pgid: Option<u32>,
    command_start_ticks: Option<u64>,
) -> Result<()> {
    let _meta = lock_meta_exclusive(state_dir)?;
    let Some(mut receipt) = read_single_receipt(state_dir, request_id) else {
        return Ok(());
    };
    if receipt.state != State::Admitted {
        return Ok(());
    }
    let hp = receipt.holder_process.get_or_insert(HolderProcess {
        holder_pid: None,
        holder_start_ticks: None,
        command_pgid: None,
        command_start_ticks: None,
    });
    if let Some(pid) = holder_pid {
        hp.holder_pid = Some(pid);
        hp.holder_start_ticks = holder_start_ticks;
    }
    if let Some(pgid) = command_pgid {
        hp.command_pgid = Some(pgid);
        hp.command_start_ticks = command_start_ticks;
    }
    write_receipt(state_dir, &receipt)?;
    Ok(())
}

fn write_ownership_ticket(path: &Path, ticket: &OwnershipTicket) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec_pretty(ticket)?;
    write_atomic_file(path, &bytes)
}

fn resolve_token_file_path(explicit: Option<&PathBuf>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.clone());
    }
    std::env::var_os(ENV_TOKEN_FILE)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn resolve_rebind_request(explicit: Option<&RebindToken>) -> Result<Option<RebindToken>> {
    if let Some(rebind) = explicit {
        return Ok(Some(rebind.clone()));
    }
    let Some(raw_path) = std::env::var_os(ENV_REBIND_FILE).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let path = PathBuf::from(raw_path);
    let file = open_existing_regular_ro(&path)?
        .with_context(|| format!("admission rebind file {} does not exist", path.display()))?;
    let mut bytes = Vec::new();
    file.take(65536).read_to_end(&mut bytes)?;
    #[derive(Deserialize)]
    struct RawRebind {
        request_id: String,
        ownership_token: String,
        #[serde(default)]
        mode: Option<RebindMode>,
    }
    let parsed: RawRebind = serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid admission rebind file {}", path.display()))?;
    let mode = match std::env::var(ENV_REBIND_MODE).ok().as_deref() {
        Some("fresh") => RebindMode::FreshOnChange,
        Some("strict") | Some("") | None => parsed.mode.unwrap_or(RebindMode::RequireEquivalent),
        Some(other) => anyhow::bail!("invalid {ENV_REBIND_MODE} value {other:?}"),
    };
    Ok(Some(RebindToken {
        request_id: parsed.request_id,
        ownership_token: parsed.ownership_token,
        mode,
    }))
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
                release_flock(Some(file));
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
        release_flock(Some(file));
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
    Unclaimed,
    ProbeFile,
}

/// Reconcile dead/interrupted waiters and stale `admitted` receipts on disk
/// under `meta.lock`, recomputing 1-based scheduled queue positions for all
/// live waiters under priority and two-turn anti-starvation fairness.
fn reconcile_on_disk(
    state_dir: &Path,
    lock_path: &Path,
    probe: LockHolderProbe<'_>,
) -> Result<(Vec<Receipt>, bool, FairnessState)> {
    let mut receipts = read_all_receipts(state_dir)?;
    let mut fairness = read_fairness_state(state_dir);
    let now_ns = crate::verification_timing::monotonic_ns();
    let now_wall = rfc3339_now();
    let mut mutated = false;

    let active_holder_id: Option<String> = match probe {
        LockHolderProbe::AcquiredBy(id) => Some(id.to_string()),
        LockHolderProbe::Unclaimed => None,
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
                    if receipt.cancel_requested == Some(true) {
                        receipt.state = State::Cancelled;
                        receipt
                            .reason
                            .get_or_insert_with(|| "cancelled".to_string());
                    } else {
                        receipt.state = State::Finished;
                    }
                    receipt.position = None;
                    receipt.finished_at.get_or_insert_with(|| now_wall.clone());
                    receipt.finished_ns = receipt.finished_ns.or(now_ns);
                    write_receipt(state_dir, receipt)?;
                    remove_cancel_marker(state_dir, &receipt.request_id);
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
                    receipt
                        .reason
                        .get_or_insert_with(|| "interrupted-waiter".to_string());
                    write_receipt(state_dir, receipt)?;
                    let _ = fs::remove_file(waiter_lock_path(state_dir, &receipt.request_id));
                    remove_cancel_marker(state_dir, &receipt.request_id);
                    mutated = true;
                }
            }
            State::Expired | State::Cancelled | State::Finished => {}
        }
    }

    let live_waiter_refs: Vec<&Receipt> = receipts
        .iter()
        .filter(|receipt| receipt.state == State::Waiting)
        .collect();
    if normalize_fairness(&mut fairness, &live_waiter_refs) {
        write_fairness_state(state_dir, &fairness)?;
        mutated = true;
    }

    // Recompute 1-based scheduled positions for all live waiters.
    let entries: Vec<ScheduleEntry> = receipts
        .iter()
        .enumerate()
        .filter(|(_, receipt)| receipt.state == State::Waiting)
        .map(|(index, receipt)| ScheduleEntry::from_receipt(index, receipt))
        .collect();
    let schedule = compute_schedule(
        &entries,
        fairness.consecutive_priority_bypasses,
        fairness.max_priority_bypasses,
    );
    for (offset, turn) in schedule.iter().enumerate() {
        let position = offset + 1;
        let receipt = &mut receipts[turn.index];
        if receipt.position != Some(position) {
            receipt.position = Some(position);
            write_receipt(state_dir, receipt)?;
            mutated = true;
        }
    }

    if mutated {
        prune_terminal_receipts(state_dir, &receipts);
        touch_wake(state_dir);
    }

    Ok((receipts, mutated, fairness))
}

#[allow(clippy::too_many_arguments)]
fn complete_admission_under_meta(
    state_dir: &Path,
    lock_path: &Path,
    lock_file: &mut File,
    receipt: &mut Receipt,
    started: Instant,
    all_receipts: &mut [Receipt],
    fairness: &mut FairnessState,
    cleanup: Option<&mut WaitingCleanup>,
) -> Result<u64> {
    if let Some(disk_bypass) = all_receipts
        .iter()
        .find(|other| other.request_id == receipt.request_id)
        .and_then(|other| other.bypass_count)
    {
        receipt.bypass_count = Some(disk_bypass);
    }
    let waited_ms = started.elapsed().as_millis() as u64;
    let admitted_ns = crate::verification_timing::monotonic_ns();
    receipt.state = State::Admitted;
    receipt.position = Some(0);
    receipt.waited_ms = waited_ms;
    receipt.admitted_at = Some(rfc3339_now());
    receipt.admitted_ns = admitted_ns;

    let mut other_waiters: Vec<&mut Receipt> = all_receipts
        .iter_mut()
        .filter(|other| other.state == State::Waiting && other.request_id != receipt.request_id)
        .collect();
    apply_admission_fairness(fairness, receipt, &mut other_waiters);
    for other in &other_waiters {
        write_receipt(state_dir, other)?;
    }
    write_fairness_state(state_dir, fairness)?;
    write_lock_owner(lock_file, receipt)?;
    write_receipt(state_dir, receipt)?;
    if let Some(cleanup) = cleanup {
        cleanup.disarm();
    }
    let _ = reconcile_on_disk(
        state_dir,
        lock_path,
        LockHolderProbe::AcquiredBy(&receipt.request_id),
    )?;
    touch_wake(state_dir);
    Ok(waited_ms)
}

fn mark_finished(state_dir: &Path, lock_path: &Path, request_id: &str) -> Result<()> {
    let _meta = lock_meta_exclusive(state_dir)?;
    let path = receipt_path(state_dir, request_id);
    if let Ok(Some(file)) = open_existing_regular_ro(&path) {
        let mut bytes = Vec::new();
        if file.take(65536).read_to_end(&mut bytes).is_ok() {
            if let Ok(mut receipt) = serde_json::from_slice::<Receipt>(&bytes) {
                if receipt.state == State::Admitted {
                    if receipt.cancel_requested == Some(true) {
                        receipt.state = State::Cancelled;
                        receipt
                            .reason
                            .get_or_insert_with(|| "cancelled".to_string());
                    } else {
                        receipt.state = State::Finished;
                    }
                    receipt.position = None;
                    receipt.finished_at = Some(rfc3339_now());
                    receipt.finished_ns = crate::verification_timing::monotonic_ns();
                    write_receipt(state_dir, &receipt)?;
                    remove_cancel_marker(state_dir, request_id);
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
        remove_cancel_marker(&self.state_dir, &self.request_id);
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
            release_flock(self.waiter_lock.take());
            let _ = fs::remove_file(waiter_lock_path(&self.state_dir, &self.request_id));
            let _ = reconcile_on_disk(&self.state_dir, &self.lock_path, LockHolderProbe::ProbeFile);
            touch_wake(&self.state_dir);
        } else {
            release_flock(self.waiter_lock.take());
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

/// Validate and apply an owned equivalent rebind under `meta.lock`.
///
/// Preserves `(arrival_seq, bypass_count)` ONLY when the ownership token,
/// resource name, owner identity `(project, change, gate)`, work fingerprint,
/// and priority role all match a live `Waiting` request that has not been
/// cancelled. Changing work, owner, or priority never inherits the old
/// `arrival_seq`.
fn apply_rebind_under_meta(
    state_dir: &Path,
    existing: &mut [Receipt],
    request: &Request,
    new_request_id: &str,
    owner: &OwnerIdentity,
    work_key: &str,
    rebind: &RebindToken,
) -> Result<Option<(u64, Option<u32>, String)>> {
    crate::ids::validate_id_component(&rebind.request_id).context("invalid rebind request_id")?;
    let Some(prev) = existing
        .iter_mut()
        .find(|other| other.request_id == rebind.request_id)
    else {
        anyhow::bail!(
            "cannot rebind unknown admission request {} on {:?}",
            rebind.request_id,
            request.name
        );
    };
    if !verify_ownership_token(prev, &rebind.ownership_token) {
        anyhow::bail!(
            "cannot rebind {} on {:?}: invalid ownership token",
            rebind.request_id,
            request.name
        );
    }
    if prev.name != request.name {
        anyhow::bail!(
            "cannot rebind {}: resource mismatch ({:?} != {:?}); fresh admission required",
            rebind.request_id,
            prev.name,
            request.name
        );
    }
    if prev.owner.project != owner.project
        || prev.owner.change != owner.change
        || prev.owner.gate != owner.gate
    {
        anyhow::bail!(
            "cannot rebind {} on {:?}: owner identity mismatch (expected {}/{}/{}, got {}/{}/{}); fresh admission required",
            rebind.request_id,
            request.name,
            prev.owner.project,
            prev.owner.change,
            prev.owner.gate,
            owner.project,
            owner.change,
            owner.gate
        );
    }
    if prev.state != State::Waiting || prev.cancel_requested == Some(true) {
        anyhow::bail!(
            "cannot rebind {} on {:?}: request is not waiting (state {}); fresh admission required",
            rebind.request_id,
            request.name,
            prev.state.as_str()
        );
    }
    let work_matches = prev.work_key.as_deref() == Some(work_key);
    let role_matches = prev.role == request.role;
    if !work_matches || !role_matches {
        let mut reasons = Vec::new();
        if !work_matches {
            reasons.push("work fingerprint changed");
        }
        if !role_matches {
            reasons.push("priority role changed");
        }
        let summary = reasons.join(" and ");
        return match rebind.mode {
            RebindMode::RequireEquivalent => anyhow::bail!(
                "cannot rebind {} on {:?}: {summary}; fresh admission required",
                rebind.request_id,
                request.name
            ),
            RebindMode::FreshOnChange => Ok(None),
        };
    }

    let preserved_seq = prev.arrival_seq;
    let preserved_bypass = prev.bypass_count;
    let prev_id = prev.request_id.clone();
    let now_ns = crate::verification_timing::monotonic_ns();
    let now_wall = rfc3339_now();
    prev.state = State::Cancelled;
    prev.position = None;
    prev.waited_ms = waited_ms_since(prev.arrival_ns, now_ns);
    prev.finished_at = Some(now_wall.clone());
    prev.finished_ns = now_ns;
    prev.cancel_requested = Some(true);
    prev.cancel_requested_at = Some(now_wall);
    prev.reason = Some("rebound".to_string());
    prev.rebound_to = Some(new_request_id.to_string());
    write_receipt(state_dir, prev)?;
    write_cancel_marker(state_dir, &prev_id);
    Ok(Some((preserved_seq, preserved_bypass, prev_id)))
}

/// A pre-registered admission ticket that can be inspected or safely cancelled
/// before launch (before acquiring the exclusive lock or starting a command).
#[allow(dead_code)]
pub struct PreparedAdmission {
    lock_path: PathBuf,
    state_dir: PathBuf,
    request: Request,
    receipt: Receipt,
    ownership_token: String,
    work_key: String,
    started: Instant,
    deadline: Instant,
    cleanup: WaitingCleanup,
}

#[allow(dead_code)]
impl PreparedAdmission {
    pub fn request_id(&self) -> &str {
        &self.receipt.request_id
    }

    pub fn ownership_token(&self) -> &str {
        &self.ownership_token
    }

    pub fn arrival_seq(&self) -> u64 {
        self.receipt.arrival_seq
    }

    pub fn work_key(&self) -> &str {
        &self.work_key
    }

    pub fn ticket(&self) -> OwnershipTicket {
        OwnershipTicket {
            schema: RECEIPT_SCHEMA.to_string(),
            request_id: self.receipt.request_id.clone(),
            name: self.receipt.name.clone(),
            ownership_token: self.ownership_token.clone(),
            work_key: self.work_key.clone(),
            role: self.receipt.role,
            arrival_seq: self.receipt.arrival_seq,
            owner: self.receipt.owner.clone(),
        }
    }

    /// Proceed from a prepared ticket to exclusive lock acquisition. If the
    /// ticket was cancelled before launch, refuses cleanly without acquiring
    /// the lock or running a command.
    pub fn acquire(self) -> Result<(Option<Lease>, u64)> {
        let lock_file = open_regular_rw(&self.lock_path)?;
        acquire_wait_loop(
            self.request,
            self.state_dir,
            self.lock_path,
            lock_file,
            self.receipt,
            self.ownership_token,
            self.work_key,
            self.started,
            self.deadline,
            self.cleanup,
            true,
        )
    }
}

/// Pre-register an owned admission request in the queue before launching or
/// entering the lock-acquisition wait loop, allowing clean cancellation before
/// launch.
#[allow(dead_code)]
pub fn prepare(
    request: &Request,
    cwd: &Path,
    change: &str,
    gate: &str,
) -> Result<PreparedAdmission> {
    let root = exclusive_root()?;
    let key = lock_key(&request.name);
    let (lock_path, state_dir) = ensure_state_layout(&root, &key, &request.name)?;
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
    let ownership_token = generate_ownership_token()?;
    let ownership_token_hash = hash_ownership_token(&ownership_token);
    let work_key = request
        .work_key
        .clone()
        .unwrap_or_else(|| default_work_key(&project, change, gate));
    let rebind = resolve_rebind_request(request.rebind.as_ref())?;

    let owner = OwnerIdentity {
        pid,
        pid_start_ticks,
        project,
        change: change.to_string(),
        gate: gate.to_string(),
    };
    let mut receipt = Receipt {
        schema: RECEIPT_SCHEMA.to_string(),
        request_id: request_id.clone(),
        name: request.name.clone(),
        role: request.role,
        arrival_seq: 0,
        arrival_ns,
        arrived_at,
        owner: owner.clone(),
        state: State::Waiting,
        position: None,
        admission_ms,
        deadline_ns,
        deadline_at,
        waited_ms: 0,
        admitted_at: None,
        admitted_ns: None,
        finished_at: None,
        finished_ns: None,
        exit_code: None,
        reason: None,
        bypass_count: None,
        priority_bypass: None,
        anti_starvation: None,
        work_key: Some(work_key.clone()),
        ownership_token_hash: Some(ownership_token_hash),
        holder_process: None,
        cancel_requested: None,
        cancel_requested_at: None,
        rebound_from: None,
        rebound_to: None,
    };

    let waiter_lock = {
        let _meta = lock_meta_exclusive(&state_dir)?;
        let (mut existing, _, _) =
            reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
        if let Some(rebind) = rebind.as_ref() {
            if let Some((seq, bypass, prev_id)) = apply_rebind_under_meta(
                &state_dir,
                &mut existing,
                request,
                &receipt.request_id,
                &owner,
                &work_key,
                rebind,
            )? {
                receipt.arrival_seq = seq;
                receipt.bypass_count = bypass;
                receipt.rebound_from = Some(prev_id);
            } else {
                receipt.arrival_seq = next_arrival_seq(&state_dir)?;
            }
        } else {
            receipt.arrival_seq = next_arrival_seq(&state_dir)?;
        }

        let waiter_file = open_regular_rw(&waiter_lock_path(&state_dir, &receipt.request_id))?;
        // SAFETY: exclusive non-blocking flock on our brand-new per-waiter lock file.
        if unsafe { libc::flock(waiter_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("cannot acquire exclusive waiter liveness lock");
        }
        receipt.state = State::Waiting;
        write_receipt(&state_dir, &receipt)?;
        let (reconciled, _, _) =
            reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
        receipt.position = reconciled
            .iter()
            .find(|r| r.request_id == receipt.request_id)
            .and_then(|r| r.position);
        touch_wake(&state_dir);
        waiter_file
    };

    if let Some(token_path) = resolve_token_file_path(request.token_file.as_ref()) {
        write_ownership_ticket(
            &token_path,
            &OwnershipTicket {
                schema: RECEIPT_SCHEMA.to_string(),
                request_id: receipt.request_id.clone(),
                name: receipt.name.clone(),
                ownership_token: ownership_token.clone(),
                work_key: work_key.clone(),
                role: receipt.role,
                arrival_seq: receipt.arrival_seq,
                owner: receipt.owner.clone(),
            },
        )?;
    }

    let cleanup = WaitingCleanup {
        state_dir: state_dir.clone(),
        lock_path: lock_path.clone(),
        request_id,
        waiter_lock: Some(waiter_lock),
        started,
        active: true,
    };

    Ok(PreparedAdmission {
        lock_path,
        state_dir,
        request: request.clone(),
        receipt,
        ownership_token,
        work_key,
        started,
        deadline,
        cleanup,
    })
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
    let ownership_token = generate_ownership_token()?;
    let ownership_token_hash = hash_ownership_token(&ownership_token);
    let work_key = request
        .work_key
        .clone()
        .unwrap_or_else(|| default_work_key(&project, change, gate));
    let rebind = resolve_rebind_request(request.rebind.as_ref())?;
    let token_path = resolve_token_file_path(request.token_file.as_ref());

    let owner = OwnerIdentity {
        pid,
        pid_start_ticks,
        project,
        change: change.to_string(),
        gate: gate.to_string(),
    };

    let mut receipt = Receipt {
        schema: RECEIPT_SCHEMA.to_string(),
        request_id: request_id.clone(),
        name: request.name.clone(),
        role: request.role,
        arrival_seq: 0,
        arrival_ns,
        arrived_at,
        owner: owner.clone(),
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
        bypass_count: None,
        priority_bypass: None,
        anti_starvation: None,
        work_key: Some(work_key.clone()),
        ownership_token_hash: Some(ownership_token_hash),
        holder_process: None,
        cancel_requested: None,
        cancel_requested_at: None,
        rebound_from: None,
        rebound_to: None,
    };

    // Fast path and atomic queue registration under `meta.lock`.
    let (admitted_immediately, initial_position, waiter_lock) = {
        let _meta = lock_meta_exclusive(&state_dir)?;
        let (mut existing, _, mut fairness) =
            reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
        if let Some(rebind) = rebind.as_ref() {
            if let Some((seq, bypass, prev_id)) = apply_rebind_under_meta(
                &state_dir,
                &mut existing,
                request,
                &receipt.request_id,
                &owner,
                &work_key,
                rebind,
            )? {
                receipt.arrival_seq = seq;
                receipt.bypass_count = bypass;
                receipt.rebound_from = Some(prev_id);
            } else {
                receipt.arrival_seq = next_arrival_seq(&state_dir)?;
            }
        } else {
            receipt.arrival_seq = next_arrival_seq(&state_dir)?;
        }

        let mut candidate_entries: Vec<ScheduleEntry> = existing
            .iter()
            .enumerate()
            .filter(|(_, other)| other.state == State::Waiting)
            .map(|(index, other)| ScheduleEntry::from_receipt(index, other))
            .collect();
        let self_index = existing.len();
        candidate_entries.push(ScheduleEntry::from_receipt(self_index, &receipt));
        let schedule = compute_schedule(
            &candidate_entries,
            fairness.consecutive_priority_bypasses,
            fairness.max_priority_bypasses,
        );
        let scheduled_position = schedule
            .iter()
            .position(|turn| turn.index == self_index)
            .map(|offset| offset + 1)
            .unwrap_or(candidate_entries.len());

        let try_immediate = if scheduled_position == 1 {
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
            complete_admission_under_meta(
                &state_dir,
                &lock_path,
                &mut lock_file,
                &mut receipt,
                started,
                &mut existing,
                &mut fairness,
                None,
            )?;
            (true, 0usize, None)
        } else {
            let waiter_file = open_regular_rw(&waiter_lock_path(&state_dir, &receipt.request_id))?;
            // SAFETY: exclusive non-blocking flock on our brand-new per-waiter lock file.
            if unsafe { libc::flock(waiter_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("cannot acquire exclusive waiter liveness lock");
            }
            receipt.state = State::Waiting;
            receipt.position = Some(scheduled_position);
            write_receipt(&state_dir, &receipt)?;
            let (reconciled, _, _) =
                reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
            let pos = reconciled
                .iter()
                .find(|r| r.request_id == receipt.request_id)
                .and_then(|r| r.position)
                .unwrap_or(scheduled_position);
            touch_wake(&state_dir);
            (false, pos, Some(waiter_file))
        }
    };

    if let Some(token_path) = token_path {
        write_ownership_ticket(
            &token_path,
            &OwnershipTicket {
                schema: RECEIPT_SCHEMA.to_string(),
                request_id: receipt.request_id.clone(),
                name: receipt.name.clone(),
                ownership_token: ownership_token.clone(),
                work_key: work_key.clone(),
                role: receipt.role,
                arrival_seq: receipt.arrival_seq,
                owner: receipt.owner.clone(),
            },
        )?;
    }

    if admitted_immediately {
        crate::gitio::forget_answers();
        return Ok((
            Some(Lease {
                file: Some(lock_file),
                state_dir,
                lock_path,
                name: request.name.clone(),
                request_id,
                ownership_token,
                work_key,
                arrival_seq: receipt.arrival_seq,
                finished: false,
            }),
            receipt.waited_ms,
        ));
    }

    receipt.position = Some(initial_position);
    let cleanup = WaitingCleanup {
        state_dir: state_dir.clone(),
        lock_path: lock_path.clone(),
        request_id,
        waiter_lock,
        started,
        active: true,
    };

    acquire_wait_loop(
        request.clone(),
        state_dir,
        lock_path,
        lock_file,
        receipt,
        ownership_token,
        work_key,
        started,
        deadline,
        cleanup,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn acquire_wait_loop(
    request: Request,
    state_dir: PathBuf,
    lock_path: PathBuf,
    mut owned_lock_file: File,
    mut receipt: Receipt,
    ownership_token: String,
    work_key: String,
    started: Instant,
    deadline: Instant,
    mut cleanup: WaitingCleanup,
    from_prepared: bool,
) -> Result<(Option<Lease>, u64)> {
    // Arm inotify before inspecting queue state so no state transition can be missed.
    let watch = WatchSet::arm(&state_dir, &lock_path)?;
    let initial_position = receipt.position.unwrap_or(1);
    let initial_owner = read_lock_owner(&lock_path);
    if !from_prepared {
        emit_stderr_line(&format!(
            "waiting for exclusive {:?} (request {}, role {}, position {}, deadline {}): {}",
            request.name,
            receipt.request_id,
            receipt.role.as_str(),
            initial_position,
            receipt.deadline_at,
            format_holder_summary(initial_owner.as_ref()),
        ));
    }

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

        enum LoopStep {
            Admitted(u64),
            Cancelled(String),
            Wait(usize),
        }

        let step = {
            let _meta = lock_meta_exclusive(&state_dir)?;
            let (mut all, _, mut fairness) =
                reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
            let my_receipt = all.iter().find(|r| r.request_id == receipt.request_id);
            let cancelled_reason = match my_receipt {
                None => Some("cancelled".to_string()),
                Some(r) if r.state != State::Waiting || r.cancel_requested == Some(true) => {
                    Some(r.reason.clone().unwrap_or_else(|| "cancelled".to_string()))
                }
                Some(_) => None,
            };
            if let Some(reason) = cancelled_reason {
                cleanup.disarm();
                touch_wake(&state_dir);
                LoopStep::Cancelled(reason)
            } else {
                let pos = my_receipt.and_then(|r| r.position).unwrap_or(1);
                let acquired = if pos == 1 {
                    // SAFETY: non-blocking flock check on our own lock file descriptor.
                    if unsafe {
                        libc::flock(owned_lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB)
                    } == 0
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
                    let waited_ms = complete_admission_under_meta(
                        &state_dir,
                        &lock_path,
                        &mut owned_lock_file,
                        &mut receipt,
                        started,
                        &mut all,
                        &mut fairness,
                        Some(&mut cleanup),
                    )?;
                    LoopStep::Admitted(waited_ms)
                } else {
                    LoopStep::Wait(pos)
                }
            }
        };

        let position = match step {
            LoopStep::Admitted(waited_ms) => {
                drop(lock_waiter);
                crate::gitio::forget_answers();
                emit_stderr_line(&format!(
                    "exclusive {:?} (request {}): admitted after {:.3}s",
                    request.name,
                    receipt.request_id,
                    waited_ms as f64 / 1000.0
                ));
                return Ok((
                    Some(Lease {
                        file: Some(owned_lock_file),
                        state_dir,
                        lock_path,
                        name: request.name,
                        request_id: receipt.request_id,
                        ownership_token,
                        work_key,
                        arrival_seq: receipt.arrival_seq,
                        finished: false,
                    }),
                    waited_ms,
                ));
            }
            LoopStep::Cancelled(reason) => {
                drop(lock_waiter);
                // SAFETY: ensure no transient flock remains on our open file description.
                unsafe {
                    libc::flock(owned_lock_file.as_raw_fd(), libc::LOCK_UN);
                }
                drop(owned_lock_file);
                emit_stderr_line(&format!(
                    "exclusive {:?} (request {}): cancelled ({})",
                    request.name, receipt.request_id, reason
                ));
                return Err(Cancelled {
                    name: request.name,
                    request_id: receipt.request_id,
                    reason,
                }
                .into());
            }
            LoopStep::Wait(pos) => pos,
        };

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
            // Drop lock files before marking expired so a racing waiter cannot retain flock.
            // SAFETY: release any transient flock on our shared open file description.
            unsafe {
                libc::flock(owned_lock_file.as_raw_fd(), libc::LOCK_UN);
            }
            drop(owned_lock_file);
            let waited_ms = started.elapsed().as_millis() as u64;
            let _meta = lock_meta_exclusive(&state_dir)?;
            if let Some(disk) = read_single_receipt(&state_dir, &receipt.request_id) {
                if disk.state == State::Cancelled || disk.cancel_requested == Some(true) {
                    cleanup.disarm();
                    let reason = disk.reason.unwrap_or_else(|| "cancelled".to_string());
                    return Err(Cancelled {
                        name: request.name,
                        request_id: receipt.request_id,
                        reason,
                    }
                    .into());
                }
                receipt.bypass_count = disk.bypass_count;
            }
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

        // Only the scheduled position-1 waiter arms the blocking kernel flock
        // helper. If a higher-priority waiter demotes us past position 1, stop
        // the helper and release any flock it may have raced into acquiring.
        if position == 1 && lock_waiter.is_none() {
            lock_waiter = Some(WaiterChild::spawn(owned_lock_file.as_raw_fd())?);
        } else if position > 1 && lock_waiter.is_some() {
            drop(lock_waiter.take());
            // SAFETY: unlocks only our own open file description after the
            // helper child has been killed and reaped.
            unsafe {
                libc::flock(owned_lock_file.as_raw_fd(), libc::LOCK_UN);
            }
            touch_wake(&state_dir);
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
                // Confirm under `meta.lock` that we are still waiting, not
                // cancelled, and still scheduled at position 1; otherwise yield
                // the lock cleanly so the rightful waiter takes the turn.
                enum ReadyStep {
                    Admitted(u64),
                    Cancelled(String),
                    Yield,
                }
                let ready_step = {
                    let _meta = lock_meta_exclusive(&state_dir)?;
                    let (mut all, _, mut fairness) =
                        reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::Unclaimed)?;
                    let my_receipt = all.iter().find(|r| r.request_id == receipt.request_id);
                    let cancelled_reason = match my_receipt {
                        None => Some("cancelled".to_string()),
                        Some(r)
                            if r.state != State::Waiting || r.cancel_requested == Some(true) =>
                        {
                            Some(r.reason.clone().unwrap_or_else(|| "cancelled".to_string()))
                        }
                        Some(_) => None,
                    };
                    if let Some(reason) = cancelled_reason {
                        // SAFETY: releases our transient exclusive flock immediately.
                        unsafe {
                            libc::flock(owned_lock_file.as_raw_fd(), libc::LOCK_UN);
                        }
                        cleanup.disarm();
                        touch_wake(&state_dir);
                        ReadyStep::Cancelled(reason)
                    } else if my_receipt.and_then(|r| r.position) == Some(1) {
                        let waited_ms = complete_admission_under_meta(
                            &state_dir,
                            &lock_path,
                            &mut owned_lock_file,
                            &mut receipt,
                            started,
                            &mut all,
                            &mut fairness,
                            Some(&mut cleanup),
                        )?;
                        ReadyStep::Admitted(waited_ms)
                    } else {
                        // SAFETY: releases our transient exclusive flock so the
                        // newly scheduled position-1 waiter can take it.
                        unsafe {
                            libc::flock(owned_lock_file.as_raw_fd(), libc::LOCK_UN);
                        }
                        touch_wake(&state_dir);
                        ReadyStep::Yield
                    }
                };
                match ready_step {
                    ReadyStep::Admitted(waited_ms) => {
                        crate::gitio::forget_answers();
                        emit_stderr_line(&format!(
                            "exclusive {:?} (request {}): admitted after {:.3}s",
                            request.name,
                            receipt.request_id,
                            waited_ms as f64 / 1000.0
                        ));
                        return Ok((
                            Some(Lease {
                                file: Some(owned_lock_file),
                                state_dir,
                                lock_path,
                                name: request.name,
                                request_id: receipt.request_id,
                                ownership_token,
                                work_key,
                                arrival_seq: receipt.arrival_seq,
                                finished: false,
                            }),
                            waited_ms,
                        ));
                    }
                    ReadyStep::Cancelled(reason) => {
                        drop(owned_lock_file);
                        emit_stderr_line(&format!(
                            "exclusive {:?} (request {}): cancelled ({})",
                            request.name, receipt.request_id, reason
                        ));
                        return Err(Cancelled {
                            name: request.name,
                            request_id: receipt.request_id,
                            reason,
                        }
                        .into());
                    }
                    ReadyStep::Yield => {}
                }
            }
            PollOutcome::StateChanged | PollOutcome::Timeout => {}
        }
    }
}

/// Safely cancel an owned waiting or running admission request.
///
/// Verifies the ownership capability token, optional owner project, and live
/// `(pid, pid_start_ticks)` / process-group leadership at the exact point of
/// action before mutating state or signalling. Never kills the lock holder
/// subreaper or unlocks `<key>.lock` while any owned descendant remains alive,
/// and never disturbs another owner or successor.
pub fn cancel(
    name: &str,
    request_id: &str,
    token: &str,
    opts: &CancelOptions,
) -> Result<CancelReport> {
    let root = exclusive_root()?;
    cancel_under_root(&root, name, request_id, token, opts)
}

fn cancel_under_root(
    root: &Path,
    name: &str,
    request_id: &str,
    token: &str,
    opts: &CancelOptions,
) -> Result<CancelReport> {
    crate::ids::validate_id_component(request_id).context("invalid admission request_id")?;
    let key = lock_key(name);
    let state_dir = state_dir_for(root, &key);
    let lock_path = lock_path_for(root, &key);
    anyhow::ensure!(
        state_dir.is_dir(),
        "unknown exclusive admission request {request_id} on {name:?}"
    );
    ensure_safe_dir(&state_dir)?;

    enum Action {
        Done(Box<CancelReport>),
        WaitForDrain {
            signalled_pgid: Option<u32>,
            already_cancelling: bool,
        },
    }

    let action = {
        let _meta = lock_meta_exclusive(&state_dir)?;
        let Some(mut receipt) = read_single_receipt(&state_dir, request_id) else {
            anyhow::bail!("unknown exclusive admission request {request_id} on {name:?}");
        };

        // Always verify ownership token FIRST before exposing or mutating state.
        if !verify_ownership_token(&receipt, token) {
            anyhow::bail!("refusing to cancel {request_id} on {name:?}: invalid ownership token");
        }
        if receipt.name != name {
            anyhow::bail!(
                "refusing to cancel {request_id}: resource mismatch ({:?} != {:?})",
                receipt.name,
                name
            );
        }
        if let Some(expected_project) = opts.project.as_deref() {
            let expected = fs::canonicalize(expected_project)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| expected_project.to_string());
            let recorded = fs::canonicalize(&receipt.owner.project)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| receipt.owner.project.clone());
            if expected != recorded {
                anyhow::bail!(
                    "refusing to cancel {request_id} on {name:?}: owner project mismatch (request belongs to {}, caller is {})",
                    receipt.owner.project,
                    expected_project
                );
            }
        }

        match receipt.state {
            State::Cancelled => Action::Done(Box::new(CancelReport {
                name: name.to_string(),
                request_id: request_id.to_string(),
                outcome: CancelOutcome::AlreadyCancelled,
                state: receipt.state,
                held: probe_lock_held(&lock_path),
                signalled_pgid: None,
                reason: receipt.reason.clone(),
                receipt,
            })),
            State::Finished | State::Expired => {
                anyhow::bail!(
                    "cannot cancel {request_id} on {name:?}: request already {}",
                    receipt.state.as_str()
                );
            }
            State::Waiting => {
                let waiter_alive = is_waiter_alive(&state_dir, &receipt);
                if waiter_alive {
                    if let ProcessVerify::Mismatch(msg) =
                        verify_live_pid(receipt.owner.pid, receipt.owner.pid_start_ticks)
                    {
                        anyhow::bail!("refusing to cancel {request_id} on {name:?}: {msg}");
                    }
                }
                let now_ns = crate::verification_timing::monotonic_ns();
                let now_wall = rfc3339_now();
                let reason = opts.reason.clone().unwrap_or_else(|| {
                    if waiter_alive {
                        "cancelled".to_string()
                    } else {
                        "cancelled-lost-caller".to_string()
                    }
                });
                receipt.state = State::Cancelled;
                receipt.position = None;
                receipt.cancel_requested = Some(true);
                receipt.cancel_requested_at = Some(now_wall.clone());
                receipt.waited_ms = waited_ms_since(receipt.arrival_ns, now_ns);
                receipt.finished_at = Some(now_wall);
                receipt.finished_ns = now_ns;
                receipt.reason = Some(reason.clone());
                write_receipt(&state_dir, &receipt)?;
                write_cancel_marker(&state_dir, request_id);
                if !waiter_alive {
                    let _ = fs::remove_file(waiter_lock_path(&state_dir, request_id));
                    remove_cancel_marker(&state_dir, request_id);
                }
                let _ = reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
                touch_wake(&state_dir);
                Action::Done(Box::new(CancelReport {
                    name: name.to_string(),
                    request_id: request_id.to_string(),
                    outcome: CancelOutcome::Cancelled,
                    state: receipt.state,
                    held: probe_lock_held(&lock_path),
                    signalled_pgid: None,
                    reason: Some(reason),
                    receipt,
                }))
            }
            State::Admitted => {
                let held_by_this = probe_lock_held(&lock_path)
                    && read_lock_owner(&lock_path)
                        .and_then(|owner| owner.request_id)
                        .as_deref()
                        == Some(request_id);
                if !held_by_this {
                    // Holder already exited; finalize stale receipt without touching any successor.
                    let (reconciled, _, _) =
                        reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
                    let updated = reconciled
                        .into_iter()
                        .find(|r| r.request_id == request_id)
                        .unwrap_or(receipt);
                    if updated.state == State::Cancelled {
                        return Ok(CancelReport {
                            name: name.to_string(),
                            request_id: request_id.to_string(),
                            outcome: CancelOutcome::AlreadyCancelled,
                            state: updated.state,
                            held: probe_lock_held(&lock_path),
                            signalled_pgid: None,
                            reason: updated.reason.clone(),
                            receipt: updated,
                        });
                    }
                    anyhow::bail!(
                        "cannot cancel {request_id} on {name:?}: holder already finished"
                    );
                }

                if receipt.cancel_requested == Some(true) {
                    if opts.wait {
                        Action::WaitForDrain {
                            signalled_pgid: None,
                            already_cancelling: true,
                        }
                    } else {
                        Action::Done(Box::new(CancelReport {
                            name: name.to_string(),
                            request_id: request_id.to_string(),
                            outcome: CancelOutcome::AlreadyCancelling,
                            state: receipt.state,
                            held: true,
                            signalled_pgid: None,
                            reason: receipt.reason.clone(),
                            receipt,
                        }))
                    }
                } else {
                    // Verify live process identity BEFORE mutating state or signalling.
                    let mut signal_target: Option<(u32, Option<u64>)> = None;
                    if let Some(hp) = &receipt.holder_process {
                        if let Some(pgid) = hp.command_pgid {
                            match verify_owned_process_group(pgid, hp.command_start_ticks) {
                                ProcessVerify::Mismatch(msg) => {
                                    anyhow::bail!(
                                        "refusing to cancel {request_id} on {name:?}: {msg}"
                                    );
                                }
                                ProcessVerify::AliveOwnedGroup { pgid } => {
                                    signal_target = Some((pgid, hp.command_start_ticks));
                                }
                                ProcessVerify::Gone | ProcessVerify::AliveMatchingPid => {
                                    if let Some(hpid) = hp.holder_pid {
                                        if let ProcessVerify::Mismatch(msg) =
                                            verify_live_pid(hpid, hp.holder_start_ticks)
                                        {
                                            anyhow::bail!(
                                                "refusing to cancel {request_id} on {name:?}: {msg}"
                                            );
                                        }
                                    }
                                }
                            }
                        } else if let Some(hpid) = hp.holder_pid {
                            if let ProcessVerify::Mismatch(msg) =
                                verify_live_pid(hpid, hp.holder_start_ticks)
                            {
                                anyhow::bail!("refusing to cancel {request_id} on {name:?}: {msg}");
                            }
                        }
                    } else {
                        // Admitted before spawn (or direct lease): verify owner PID start ticks.
                        if let ProcessVerify::Mismatch(msg) =
                            verify_live_pid(receipt.owner.pid, receipt.owner.pid_start_ticks)
                        {
                            anyhow::bail!("refusing to cancel {request_id} on {name:?}: {msg}");
                        }
                    }

                    let reason = opts
                        .reason
                        .clone()
                        .unwrap_or_else(|| "cancelled".to_string());
                    receipt.cancel_requested = Some(true);
                    receipt.cancel_requested_at = Some(rfc3339_now());
                    receipt.reason = Some(reason.clone());
                    write_receipt(&state_dir, &receipt)?;
                    write_cancel_marker(&state_dir, request_id);
                    touch_wake(&state_dir);

                    // Signal ONLY the verified owned command process group — NEVER the
                    // subreaper holder, so the exclusive lock stays held until the last
                    // owned descendant exits.
                    let mut signalled_pgid = None;
                    if let Some((pgid, expected_ticks)) = signal_target {
                        match verify_owned_process_group(pgid, expected_ticks) {
                            ProcessVerify::AliveOwnedGroup { pgid } => {
                                crate::process_group::kill_process_group(pgid).with_context(
                                    || format!("cannot signal owned process group {pgid}"),
                                )?;
                                signalled_pgid = Some(pgid);
                            }
                            ProcessVerify::Gone => {}
                            ProcessVerify::Mismatch(msg) => {
                                anyhow::bail!("refusing to cancel {request_id} on {name:?}: {msg}");
                            }
                            ProcessVerify::AliveMatchingPid => {}
                        }
                    }

                    if opts.wait {
                        Action::WaitForDrain {
                            signalled_pgid,
                            already_cancelling: false,
                        }
                    } else {
                        let still_held = probe_lock_held(&lock_path)
                            && read_lock_owner(&lock_path)
                                .and_then(|owner| owner.request_id)
                                .as_deref()
                                == Some(request_id);
                        if !still_held {
                            let (reconciled, _, _) = reconcile_on_disk(
                                &state_dir,
                                &lock_path,
                                LockHolderProbe::ProbeFile,
                            )?;
                            let updated = reconciled
                                .into_iter()
                                .find(|r| r.request_id == request_id)
                                .unwrap_or(receipt);
                            Action::Done(Box::new(CancelReport {
                                name: name.to_string(),
                                request_id: request_id.to_string(),
                                outcome: CancelOutcome::Cancelled,
                                state: updated.state,
                                held: probe_lock_held(&lock_path),
                                signalled_pgid,
                                reason: updated.reason.clone(),
                                receipt: updated,
                            }))
                        } else {
                            Action::Done(Box::new(CancelReport {
                                name: name.to_string(),
                                request_id: request_id.to_string(),
                                outcome: CancelOutcome::Cancelling,
                                state: receipt.state,
                                held: true,
                                signalled_pgid,
                                reason: Some(reason),
                                receipt,
                            }))
                        }
                    }
                }
            }
        }
    };

    match action {
        Action::Done(report) => Ok(*report),
        Action::WaitForDrain {
            signalled_pgid,
            already_cancelling,
        } => {
            let watch = WatchSet::arm(&state_dir, &lock_path)?;
            loop {
                watch.drain();
                let still_held_by_this = probe_lock_held(&lock_path)
                    && read_lock_owner(&lock_path)
                        .and_then(|owner| owner.request_id)
                        .as_deref()
                        == Some(request_id);
                if !still_held_by_this {
                    let _meta = lock_meta_exclusive(&state_dir)?;
                    let (reconciled, _, _) =
                        reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile)?;
                    let updated = reconciled
                        .into_iter()
                        .find(|r| r.request_id == request_id)
                        .context("cancelled admission receipt disappeared during drain")?;
                    return Ok(CancelReport {
                        name: name.to_string(),
                        request_id: request_id.to_string(),
                        outcome: if already_cancelling {
                            CancelOutcome::AlreadyCancelled
                        } else {
                            CancelOutcome::Cancelled
                        },
                        state: updated.state,
                        held: probe_lock_held(&lock_path),
                        signalled_pgid,
                        reason: updated.reason.clone(),
                        receipt: updated,
                    });
                }
                let next_wake = Instant::now() + Duration::from_millis(50);
                let _ = poll_event_or_lock(watch.as_raw_fd(), None, next_wake)?;
            }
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
    let mut fairness = if state_dir.is_dir() {
        read_fairness_state(&state_dir)
    } else {
        FairnessState::default()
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
                    receipt.state = if receipt.cancel_requested == Some(true) {
                        State::Cancelled
                    } else {
                        State::Finished
                    };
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

    let live_waiter_refs: Vec<&Receipt> = waiters.iter().collect();
    normalize_fairness(&mut fairness, &live_waiter_refs);
    let entries: Vec<ScheduleEntry> = waiters
        .iter()
        .enumerate()
        .map(|(index, receipt)| ScheduleEntry::from_receipt(index, receipt))
        .collect();
    let schedule = compute_schedule(
        &entries,
        fairness.consecutive_priority_bypasses,
        fairness.max_priority_bypasses,
    );
    let mut ordered_waiters = Vec::with_capacity(waiters.len());
    let mut slots: Vec<Option<Receipt>> = waiters.into_iter().map(Some).collect();
    for (offset, turn) in schedule.iter().enumerate() {
        if let Some(mut waiter) = slots[turn.index].take() {
            waiter.position = Some(offset + 1);
            ordered_waiters.push(waiter);
        }
    }
    let waiters = ordered_waiters;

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
                bypass_count: None,
                priority_bypass: None,
                anti_starvation: None,
                work_key: None,
                ownership_token_hash: None,
                holder_process: None,
                cancel_requested: None,
                cancel_requested_at: None,
                rebound_from: None,
                rebound_to: None,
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

    recent.sort_by(|a, b| {
        b.arrival_seq
            .cmp(&a.arrival_seq)
            .then_with(|| b.request_id.cmp(&a.request_id))
    });

    Ok(LockStatus {
        name,
        key: key.to_string(),
        held,
        held_ms,
        holder,
        waiters,
        recent,
        fairness: Some(fairness.status()),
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
            bypass_count: None,
            priority_bypass: None,
            anti_starvation: None,
            work_key: None,
            ownership_token_hash: None,
            holder_process: None,
            cancel_requested: None,
            cancel_requested_at: None,
            rebound_from: None,
            rebound_to: None,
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

        let (reconciled, mutated, _fairness) =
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

    fn synthetic_receipt(name: &str, request_id: &str, role: Role, arrival_seq: u64) -> Receipt {
        Receipt {
            schema: RECEIPT_SCHEMA.to_string(),
            request_id: request_id.to_string(),
            name: name.to_string(),
            role,
            arrival_seq,
            arrival_ns: arrival_seq * 1_000_000,
            arrived_at: rfc3339_now(),
            owner: OwnerIdentity {
                pid: std::process::id(),
                pid_start_ticks: proc_start_ticks(std::process::id()),
                project: "/tmp/proj".to_string(),
                change: request_id.to_string(),
                gate: "unit".to_string(),
            },
            state: State::Waiting,
            position: None,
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
            bypass_count: None,
            priority_bypass: None,
            anti_starvation: None,
            work_key: None,
            ownership_token_hash: None,
            holder_process: None,
            cancel_requested: None,
            cancel_requested_at: None,
            rebound_from: None,
            rebound_to: None,
        }
    }

    struct HeldWaiterLock(Option<File>);

    impl HeldWaiterLock {
        fn into_file(mut self) -> File {
            self.0.take().expect("waiter lock still held")
        }
    }

    impl Drop for HeldWaiterLock {
        fn drop(&mut self) {
            if let Some(file) = self.0.as_ref() {
                // Explicitly unlock the open file description before closing so
                // a concurrent test thread between fork() and exec() cannot keep
                // the flock alive until exec closes O_CLOEXEC descriptors.
                let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
            }
        }
    }

    fn hold_waiter_lock(state_dir: &Path, request_id: &str) -> HeldWaiterLock {
        let file = open_regular_rw(&waiter_lock_path(state_dir, request_id)).unwrap();
        assert_eq!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        HeldWaiterLock(Some(file))
    }

    #[test]
    fn priority_ordering_prefers_landing_acceptance_implementation_with_fifo_within_class() {
        let entries = vec![
            ScheduleEntry {
                index: 0,
                role: Role::Implementation,
                arrival_seq: 1,
                request_id: "i1".into(),
            },
            ScheduleEntry {
                index: 1,
                role: Role::Implementation,
                arrival_seq: 2,
                request_id: "i2".into(),
            },
            ScheduleEntry {
                index: 2,
                role: Role::Acceptance,
                arrival_seq: 3,
                request_id: "a1".into(),
            },
            ScheduleEntry {
                index: 3,
                role: Role::Acceptance,
                arrival_seq: 4,
                request_id: "a2".into(),
            },
            ScheduleEntry {
                index: 4,
                role: Role::Landing,
                arrival_seq: 5,
                request_id: "l1".into(),
            },
            ScheduleEntry {
                index: 5,
                role: Role::Landing,
                arrival_seq: 6,
                request_id: "l2".into(),
            },
        ];

        // With 2-turn anti-starvation bound:
        // 1: l1 (bypass 1), 2: l2 (bypass 2), 3: i1 (anti-starvation, resets to 0),
        // 4: a1 (bypass 1 over i2), 5: a2 (bypass 2 over i2), 6: i2 (oldest).
        let schedule = compute_schedule(&entries, 0, MAX_PRIORITY_BYPASSES);
        let ids: Vec<&str> = schedule
            .iter()
            .map(|t| entries[t.index].request_id.as_str())
            .collect();
        assert_eq!(ids, vec!["l1", "l2", "i1", "a1", "a2", "i2"]);
        assert!(schedule[0].priority_bypass);
        assert!(schedule[1].priority_bypass);
        assert!(schedule[2].anti_starvation);
        assert!(schedule[3].priority_bypass);
        assert!(schedule[4].priority_bypass);
        assert!(!schedule[5].priority_bypass);

        // Within a single class (or landing + acceptance with no older lower role),
        // FIFO order holds strictly within each role class.
        let no_bypass = vec![
            ScheduleEntry {
                index: 0,
                role: Role::Landing,
                arrival_seq: 1,
                request_id: "l1".into(),
            },
            ScheduleEntry {
                index: 1,
                role: Role::Landing,
                arrival_seq: 2,
                request_id: "l2".into(),
            },
            ScheduleEntry {
                index: 2,
                role: Role::Acceptance,
                arrival_seq: 3,
                request_id: "a1".into(),
            },
            ScheduleEntry {
                index: 3,
                role: Role::Implementation,
                arrival_seq: 4,
                request_id: "i1".into(),
            },
        ];
        let ordered = compute_schedule(&no_bypass, 0, MAX_PRIORITY_BYPASSES);
        let ordered_ids: Vec<&str> = ordered
            .iter()
            .map(|t| no_bypass[t.index].request_id.as_str())
            .collect();
        assert_eq!(ordered_ids, vec!["l1", "l2", "a1", "i1"]);
        assert!(ordered
            .iter()
            .all(|t| !t.priority_bypass && !t.anti_starvation));
    }

    #[test]
    fn two_turn_anti_starvation_bounds_consecutive_bypasses_under_continuous_landing_stream() {
        let mut queue: Vec<Receipt> = vec![
            synthetic_receipt("s", "impl-1", Role::Implementation, 1),
            synthetic_receipt("s", "impl-2", Role::Implementation, 2),
            synthetic_receipt("s", "accept-1", Role::Acceptance, 3),
        ];
        let mut fairness = FairnessState::default();
        let mut admitted_order = Vec::new();
        let mut max_consecutive = 0u32;

        // Continuously inject a new landing request before each turn for 8 turns.
        for turn in 0..8u64 {
            queue.push(synthetic_receipt(
                "s",
                &format!("land-{}", turn + 1),
                Role::Landing,
                4 + turn,
            ));

            let entries: Vec<ScheduleEntry> = queue
                .iter()
                .enumerate()
                .map(|(i, r)| ScheduleEntry::from_receipt(i, r))
                .collect();
            let (vec_pos, _) = select_next_turn(
                &entries,
                fairness.consecutive_priority_bypasses,
                fairness.max_priority_bypasses,
            )
            .unwrap();
            let mut chosen = queue.remove(vec_pos);
            let mut others: Vec<&mut Receipt> = queue.iter_mut().collect();
            apply_admission_fairness(&mut fairness, &mut chosen, &mut others);
            max_consecutive = max_consecutive.max(fairness.consecutive_priority_bypasses);
            admitted_order.push((
                chosen.request_id.clone(),
                chosen.bypass_count.unwrap_or(0),
                chosen.priority_bypass.unwrap_or(false),
                chosen.anti_starvation.unwrap_or(false),
            ));
        }

        assert!(
            max_consecutive <= MAX_PRIORITY_BYPASSES,
            "consecutive priority bypasses exceeded bound: {max_consecutive}"
        );
        let ids: Vec<&str> = admitted_order.iter().map(|t| t.0.as_str()).collect();
        // Exact 2:1 cadence: 2 landings, then oldest waiter (impl-1), then 2 landings,
        // then oldest waiter (impl-2), then 2 landings.
        assert_eq!(
            ids,
            vec!["land-1", "land-2", "impl-1", "land-3", "land-4", "impl-2", "land-5", "land-6"]
        );
        // impl-1 was bypassed exactly twice and granted via anti-starvation.
        assert_eq!(admitted_order[2].1, 2);
        assert!(admitted_order[2].3);
        // impl-2 also received an anti-starvation grant without starving.
        assert!(admitted_order[5].3);
        assert_eq!(fairness.total_anti_starvation_grants, 2);
        assert_eq!(fairness.total_priority_bypasses, 6);
    }

    #[test]
    fn equal_arrival_seq_breaks_ties_deterministically_by_request_id() {
        let tied_same_role = vec![
            ScheduleEntry {
                index: 0,
                role: Role::Landing,
                arrival_seq: 5,
                request_id: "adm-b".into(),
            },
            ScheduleEntry {
                index: 1,
                role: Role::Landing,
                arrival_seq: 5,
                request_id: "adm-a".into(),
            },
            ScheduleEntry {
                index: 2,
                role: Role::Landing,
                arrival_seq: 5,
                request_id: "adm-c".into(),
            },
        ];
        let schedule = compute_schedule(&tied_same_role, 0, MAX_PRIORITY_BYPASSES);
        let ids: Vec<&str> = schedule
            .iter()
            .map(|t| tied_same_role[t.index].request_id.as_str())
            .collect();
        assert_eq!(ids, vec!["adm-a", "adm-b", "adm-c"]);

        // Equal arrival_seq across different roles: priority wins below bound,
        // request_id oldest wins at the anti-starvation bound.
        let tied_mixed = vec![
            ScheduleEntry {
                index: 0,
                role: Role::Implementation,
                arrival_seq: 5,
                request_id: "adm-a".into(),
            },
            ScheduleEntry {
                index: 1,
                role: Role::Landing,
                arrival_seq: 5,
                request_id: "adm-b".into(),
            },
        ];
        let below = compute_schedule(&tied_mixed, 0, MAX_PRIORITY_BYPASSES);
        assert_eq!(tied_mixed[below[0].index].request_id, "adm-b");
        assert!(below[0].priority_bypass);

        let at_bound = compute_schedule(&tied_mixed, MAX_PRIORITY_BYPASSES, MAX_PRIORITY_BYPASSES);
        assert_eq!(tied_mixed[at_bound[0].index].request_id, "adm-a");
        assert!(at_bound[0].anti_starvation);
    }

    #[test]
    fn disappearing_waiter_recovers_without_stalling_or_corrupting_fairness_counter() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        let name = "unit-disappear-fairness";
        let key = lock_key(name);
        let (lock_path, state_dir) = ensure_state_layout(&root, &key, name).unwrap();
        let _lock = open_regular_rw(&lock_path).unwrap();

        // Case 1: bypassed oldest waiter (seq 1) dies while a second waiter (seq 2)
        // that was ALSO bypassed by seq 4 remains alive -> fairness counter stays 2
        // and seq 2 takes scheduled position 1 ahead of a newer landing (seq 5).
        let dead_impl = synthetic_receipt(name, "adm-i1", Role::Implementation, 1);
        let _unlocked = open_regular_rw(&waiter_lock_path(&state_dir, "adm-i1")).unwrap();
        drop(_unlocked);
        write_receipt(&state_dir, &dead_impl).unwrap();

        let live_impl = synthetic_receipt(name, "adm-i2", Role::Implementation, 2);
        let live_impl_lock = hold_waiter_lock(&state_dir, "adm-i2");
        write_receipt(&state_dir, &live_impl).unwrap();

        let live_land = synthetic_receipt(name, "adm-l3", Role::Landing, 5);
        let live_land_lock = hold_waiter_lock(&state_dir, "adm-l3");
        write_receipt(&state_dir, &live_land).unwrap();

        write_fairness_state(
            &state_dir,
            &FairnessState {
                consecutive_priority_bypasses: 2,
                max_priority_bypasses: MAX_PRIORITY_BYPASSES,
                last_bypass_arrival_seq: Some(4),
                total_priority_bypasses: 2,
                total_anti_starvation_grants: 0,
            },
        )
        .unwrap();

        let (reconciled, mutated, fairness) =
            reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile).unwrap();
        assert!(mutated);
        assert_eq!(fairness.consecutive_priority_bypasses, 2);
        let i1 = reconciled
            .iter()
            .find(|r| r.request_id == "adm-i1")
            .unwrap();
        assert_eq!(i1.state, State::Cancelled);
        let i2 = reconciled
            .iter()
            .find(|r| r.request_id == "adm-i2")
            .unwrap();
        let l3 = reconciled
            .iter()
            .find(|r| r.request_id == "adm-l3")
            .unwrap();
        assert_eq!(
            i2.position,
            Some(1),
            "surviving bypassed waiter must take anti-starvation turn"
        );
        assert_eq!(l3.position, Some(2));

        // Case 2: now adm-i2 also dies, leaving only adm-l3 (seq 5 > last_bypass 4).
        // No bypassed waiter remains, so consecutive_priority_bypasses must reset to 0.
        drop(live_impl_lock);
        let (reconciled2, mutated2, fairness2) =
            reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile).unwrap();
        assert!(mutated2);
        assert_eq!(fairness2.consecutive_priority_bypasses, 0);
        assert_eq!(fairness2.last_bypass_arrival_seq, None);
        let l3_after = reconciled2
            .iter()
            .find(|r| r.request_id == "adm-l3")
            .unwrap();
        assert_eq!(l3_after.position, Some(1));
        drop(live_land_lock);
    }

    #[test]
    fn stale_admitted_owner_recovers_cleanly_on_inspect_and_reconcile() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        let name = "unit-stale-owner";
        let key = lock_key(name);
        let (lock_path, state_dir) = ensure_state_layout(&root, &key, name).unwrap();
        let _lock = open_regular_rw(&lock_path).unwrap();

        // Persist a stale `Admitted` receipt even though nobody holds `<key>.lock`.
        let mut stale = synthetic_receipt(name, "adm-stale", Role::Landing, 1);
        stale.state = State::Admitted;
        stale.position = Some(0);
        stale.admitted_at = Some(rfc3339_now());
        write_receipt(&state_dir, &stale).unwrap();

        let waiter_impl = synthetic_receipt(name, "adm-w-impl", Role::Implementation, 2);
        let lock_impl = hold_waiter_lock(&state_dir, "adm-w-impl");
        write_receipt(&state_dir, &waiter_impl).unwrap();

        let waiter_land = synthetic_receipt(name, "adm-w-land", Role::Landing, 3);
        let lock_land = hold_waiter_lock(&state_dir, "adm-w-land");
        write_receipt(&state_dir, &waiter_land).unwrap();

        // Read-only inspection reports stale holder as Finished without mutating disk,
        // and projects priority-scheduled waiter order.
        let status = inspect_key(&root, &key, Some(name)).unwrap();
        assert!(!status.held);
        assert!(status.holder.is_none());
        assert_eq!(status.waiters.len(), 2);
        assert_eq!(status.waiters[0].request_id, "adm-w-land");
        assert_eq!(status.waiters[0].position, Some(1));
        assert_eq!(status.waiters[1].request_id, "adm-w-impl");
        assert_eq!(status.waiters[1].position, Some(2));
        assert_eq!(status.recent.len(), 1);
        assert_eq!(status.recent[0].request_id, "adm-stale");
        assert_eq!(status.recent[0].state, State::Finished);
        assert!(status.fairness.is_some());

        // Disk reconciliation finalizes stale owner and writes scheduled positions.
        let (reconciled, mutated, _) =
            reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile).unwrap();
        assert!(mutated);
        let stale_after = reconciled
            .iter()
            .find(|r| r.request_id == "adm-stale")
            .unwrap();
        assert_eq!(stale_after.state, State::Finished);
        assert!(stale_after.finished_at.is_some());
        let w_land = reconciled
            .iter()
            .find(|r| r.request_id == "adm-w-land")
            .unwrap();
        let w_impl = reconciled
            .iter()
            .find(|r| r.request_id == "adm-w-impl")
            .unwrap();
        assert_eq!(w_land.position, Some(1));
        assert_eq!(w_impl.position, Some(2));
        drop(lock_impl);
        drop(lock_land);
    }

    #[derive(Clone, Copy)]
    struct SimJob {
        id: usize,
        role: Role,
        arrive_ms: u64,
        run_ms: u64,
        admission_ms: u64,
    }

    #[derive(Debug, Default)]
    struct RoleWaitStats {
        completed: usize,
        expired: usize,
        waits_ms: Vec<u64>,
    }

    impl RoleWaitStats {
        fn summary(&self) -> (u64, u64, u64, u64, u64) {
            if self.waits_ms.is_empty() {
                return (0, 0, 0, 0, 0);
            }
            let mut sorted = self.waits_ms.clone();
            sorted.sort_unstable();
            let n = sorted.len();
            let min = sorted[0];
            let max = sorted[n - 1];
            let p50 = sorted[(n - 1) / 2];
            let p90_idx = ((9 * n).div_ceil(10)).saturating_sub(1).min(n - 1);
            let p90 = sorted[p90_idx];
            let mean = sorted.iter().sum::<u64>() / n as u64;
            (min, p50, p90, max, mean)
        }
    }

    #[derive(Debug)]
    struct SimReport {
        landing: RoleWaitStats,
        acceptance: RoleWaitStats,
        implementation: RoleWaitStats,
        all_waits_ms: Vec<u64>,
        completed: usize,
        expired: usize,
        max_consecutive_bypass: u32,
        max_waiter_bypass: u32,
        anti_starvation_grants: u64,
        busy_ms: u64,
        idle_ms: u64,
        makespan_ms: u64,
    }

    impl SimReport {
        fn role_mut(&mut self, role: Role) -> &mut RoleWaitStats {
            match role {
                Role::Landing => &mut self.landing,
                Role::Acceptance => &mut self.acceptance,
                Role::Implementation => &mut self.implementation,
            }
        }
    }

    fn simulate_workload(jobs: &[SimJob], priority_fair: bool) -> SimReport {
        #[derive(Clone)]
        struct Queued {
            job: SimJob,
            seq: u64,
            bypasses: u32,
        }

        let mut next_arrival = 0usize;
        let mut now_ms = 0u64;
        let mut busy_until_ms = 0u64;
        let mut idle_ms = 0u64;
        let mut busy_ms = 0u64;
        let mut seq = 0u64;
        let mut fairness = FairnessState::default();
        let mut queue: Vec<Queued> = Vec::new();
        let mut max_consecutive_bypass = 0u32;
        let mut max_waiter_bypass = 0u32;
        let mut report = SimReport {
            landing: RoleWaitStats::default(),
            acceptance: RoleWaitStats::default(),
            implementation: RoleWaitStats::default(),
            all_waits_ms: Vec::new(),
            completed: 0,
            expired: 0,
            max_consecutive_bypass: 0,
            max_waiter_bypass: 0,
            anti_starvation_grants: 0,
            busy_ms: 0,
            idle_ms: 0,
            makespan_ms: 0,
        };

        while next_arrival < jobs.len() || !queue.is_empty() {
            // Enqueue all jobs arriving at or before `now_ms`.
            while next_arrival < jobs.len() && jobs[next_arrival].arrive_ms <= now_ms {
                seq += 1;
                queue.push(Queued {
                    job: jobs[next_arrival],
                    seq,
                    bypasses: 0,
                });
                next_arrival += 1;
            }

            // Expire any queued jobs whose admission deadline has elapsed.
            let mut idx = 0;
            while idx < queue.len() {
                if now_ms >= queue[idx].job.arrive_ms + queue[idx].job.admission_ms {
                    let expired = queue.remove(idx);
                    report.expired += 1;
                    report.role_mut(expired.job.role).expired += 1;
                } else {
                    idx += 1;
                }
            }

            if queue.is_empty() {
                if fairness.consecutive_priority_bypasses > 0 {
                    fairness.consecutive_priority_bypasses = 0;
                    fairness.last_bypass_arrival_seq = None;
                }
                if next_arrival < jobs.len() {
                    let jump_to = jobs[next_arrival].arrive_ms;
                    if jump_to > busy_until_ms {
                        idle_ms += jump_to - busy_until_ms.max(now_ms);
                    }
                    now_ms = jump_to;
                    continue;
                }
                break;
            }

            if now_ms < busy_until_ms {
                now_ms = busy_until_ms;
                continue;
            }

            // Normalize fairness if no remaining queued waiter was bypassed by last bypass.
            if priority_fair && fairness.consecutive_priority_bypasses > 0 {
                let oldest_seq = queue.iter().map(|q| q.seq).min();
                let still_bypassed = match (oldest_seq, fairness.last_bypass_arrival_seq) {
                    (Some(oldest), Some(last)) => oldest <= last,
                    (Some(_), None) => true,
                    (None, _) => false,
                };
                if !still_bypassed {
                    fairness.consecutive_priority_bypasses = 0;
                    fairness.last_bypass_arrival_seq = None;
                }
            }

            let chosen_pos = if priority_fair {
                let entries: Vec<ScheduleEntry> = queue
                    .iter()
                    .enumerate()
                    .map(|(i, q)| ScheduleEntry {
                        index: i,
                        role: q.job.role,
                        arrival_seq: q.seq,
                        request_id: format!("sim-{:04}", q.job.id),
                    })
                    .collect();
                select_next_turn(
                    &entries,
                    fairness.consecutive_priority_bypasses,
                    fairness.max_priority_bypasses,
                )
                .unwrap()
                .0
            } else {
                queue
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, q)| q.seq)
                    .unwrap()
                    .0
            };

            let chosen = queue.remove(chosen_pos);
            let wait_ms = now_ms.saturating_sub(chosen.job.arrive_ms);
            max_waiter_bypass = max_waiter_bypass.max(chosen.bypasses);

            if priority_fair {
                let mut bypassed_older = false;
                let mut higher_waited = false;
                for other in &mut queue {
                    if chosen.seq > other.seq {
                        bypassed_older = true;
                        other.bypasses = other.bypasses.saturating_add(1);
                    }
                    if other.job.role.priority_rank() < chosen.job.role.priority_rank() {
                        higher_waited = true;
                    }
                }
                if bypassed_older {
                    fairness.consecutive_priority_bypasses += 1;
                    fairness.last_bypass_arrival_seq = Some(chosen.seq);
                    fairness.total_priority_bypasses += 1;
                    max_consecutive_bypass =
                        max_consecutive_bypass.max(fairness.consecutive_priority_bypasses);
                } else {
                    if fairness.consecutive_priority_bypasses >= fairness.max_priority_bypasses
                        && higher_waited
                    {
                        fairness.total_anti_starvation_grants += 1;
                    }
                    fairness.consecutive_priority_bypasses = 0;
                    fairness.last_bypass_arrival_seq = None;
                }
            }

            report.completed += 1;
            report.all_waits_ms.push(wait_ms);
            let role_stats = report.role_mut(chosen.job.role);
            role_stats.completed += 1;
            role_stats.waits_ms.push(wait_ms);

            busy_ms += chosen.job.run_ms;
            busy_until_ms = now_ms + chosen.job.run_ms;
            now_ms = busy_until_ms;
        }

        report.max_consecutive_bypass = max_consecutive_bypass;
        report.max_waiter_bypass = max_waiter_bypass;
        report.anti_starvation_grants = fairness.total_anti_starvation_grants;
        report.busy_ms = busy_ms;
        report.idle_ms = idle_ms;
        report.makespan_ms = busy_until_ms;
        report
    }

    #[test]
    fn fifo_vs_priority_two_turn_fairness_mixed_workload_comparison() {
        // Deterministic mixed short/long workload on one exclusive slot:
        // - Long implementation jobs (500ms run, 4500ms admission bound)
        // - Short acceptance jobs (180ms run, 2200ms admission bound)
        // - Short landing jobs (120ms run, 1600ms admission bound)
        // Starts with a backlog of long implementation jobs, followed by
        // continuous staggered mixed arrivals and a sustained landing burst
        // while implementation jobs wait.
        let mut jobs = Vec::new();
        let mut id = 0usize;
        let mut push = |role: Role, arrive_ms: u64, run_ms: u64, admission_ms: u64| {
            id += 1;
            jobs.push(SimJob {
                id,
                role,
                arrive_ms,
                run_ms,
                admission_ms,
            });
        };

        // Initial backlog: 3 long implementation jobs arrive first.
        push(Role::Implementation, 0, 500, 4500);
        push(Role::Implementation, 20, 500, 4500);
        push(Role::Implementation, 40, 500, 4500);
        // Short landing & acceptance jobs arrive behind that initial backlog.
        push(Role::Landing, 80, 120, 1600);
        push(Role::Acceptance, 120, 180, 2200);
        push(Role::Landing, 180, 120, 1600);
        push(Role::Landing, 260, 120, 1600);
        push(Role::Acceptance, 320, 180, 2200);
        push(Role::Landing, 400, 120, 1600);

        // Sustained mixed contention waves across the middle of the window.
        for wave in 0..4u64 {
            let base = 1000 + wave * 1100;
            push(Role::Implementation, base, 500, 4500);
            push(Role::Implementation, base + 40, 500, 4500);
            push(Role::Landing, base + 90, 120, 1600);
            push(Role::Acceptance, base + 140, 180, 2200);
            push(Role::Landing, base + 200, 120, 1600);
            push(Role::Landing, base + 260, 120, 1600);
        }

        // Tail burst: continuous landing arrivals while an implementation job waits.
        push(Role::Implementation, 5400, 500, 4500);
        push(Role::Landing, 5440, 120, 1600);
        push(Role::Landing, 5480, 120, 1600);
        push(Role::Landing, 5520, 120, 1600);
        push(Role::Landing, 5560, 120, 1600);
        push(Role::Acceptance, 5600, 180, 2200);

        jobs.sort_by_key(|j| (j.arrive_ms, j.id));

        let fifo = simulate_workload(&jobs, false);
        let fair = simulate_workload(&jobs, true);

        let (f_l_min, f_l_p50, f_l_p90, f_l_max, f_l_mean) = fifo.landing.summary();
        let (p_l_min, p_l_p50, p_l_p90, p_l_max, p_l_mean) = fair.landing.summary();
        let (f_a_min, f_a_p50, f_a_p90, f_a_max, f_a_mean) = fifo.acceptance.summary();
        let (p_a_min, p_a_p50, p_a_p90, p_a_max, p_a_mean) = fair.acceptance.summary();
        let (f_i_min, f_i_p50, f_i_p90, f_i_max, f_i_mean) = fifo.implementation.summary();
        let (p_i_min, p_i_p50, p_i_p90, p_i_max, p_i_mean) = fair.implementation.summary();

        let fifo_util = (fifo.busy_ms as f64 / fifo.makespan_ms.max(1) as f64) * 100.0;
        let fair_util = (fair.busy_ms as f64 / fair.makespan_ms.max(1) as f64) * 100.0;

        eprintln!(
            "WORKLOAD_COMPARISON total_jobs={}\n\
             FIFO: completed={} (L:{} A:{} I:{}) expired={} (L:{} A:{} I:{}) max_consec_bypass={} max_waiter_bypass={} anti_starvation_grants={} busy_ms={} idle_ms={} makespan_ms={} util={:.1}%\n\
               landing(ms):        min={} p50={} p90={} max={} mean={}\n\
               acceptance(ms):     min={} p50={} p90={} max={} mean={}\n\
               implementation(ms): min={} p50={} p90={} max={} mean={}\n\
             FAIR: completed={} (L:{} A:{} I:{}) expired={} (L:{} A:{} I:{}) max_consec_bypass={} max_waiter_bypass={} anti_starvation_grants={} busy_ms={} idle_ms={} makespan_ms={} util={:.1}%\n\
               landing(ms):        min={} p50={} p90={} max={} mean={}\n\
               acceptance(ms):     min={} p50={} p90={} max={} mean={}\n\
               implementation(ms): min={} p50={} p90={} max={} mean={}",
            jobs.len(),
            fifo.completed,
            fifo.landing.completed,
            fifo.acceptance.completed,
            fifo.implementation.completed,
            fifo.expired,
            fifo.landing.expired,
            fifo.acceptance.expired,
            fifo.implementation.expired,
            fifo.max_consecutive_bypass,
            fifo.max_waiter_bypass,
            fifo.anti_starvation_grants,
            fifo.busy_ms,
            fifo.idle_ms,
            fifo.makespan_ms,
            fifo_util,
            f_l_min,
            f_l_p50,
            f_l_p90,
            f_l_max,
            f_l_mean,
            f_a_min,
            f_a_p50,
            f_a_p90,
            f_a_max,
            f_a_mean,
            f_i_min,
            f_i_p50,
            f_i_p90,
            f_i_max,
            f_i_mean,
            fair.completed,
            fair.landing.completed,
            fair.acceptance.completed,
            fair.implementation.completed,
            fair.expired,
            fair.landing.expired,
            fair.acceptance.expired,
            fair.implementation.expired,
            fair.max_consecutive_bypass,
            fair.max_waiter_bypass,
            fair.anti_starvation_grants,
            fair.busy_ms,
            fair.idle_ms,
            fair.makespan_ms,
            fair_util,
            p_l_min,
            p_l_p50,
            p_l_p90,
            p_l_max,
            p_l_mean,
            p_a_min,
            p_a_p50,
            p_a_p90,
            p_a_max,
            p_a_mean,
            p_i_min,
            p_i_p50,
            p_i_p90,
            p_i_max,
            p_i_mean,
        );

        // Priority + two-turn anti-starvation strictly improves landing latency
        // and landing completion while bounding consecutive bypasses <= 2 and
        // preventing implementation starvation.
        assert!(
            fair.max_consecutive_bypass <= MAX_PRIORITY_BYPASSES,
            "consecutive priority bypasses exceeded bound: {}",
            fair.max_consecutive_bypass
        );
        assert!(
            fair.anti_starvation_grants > 0,
            "expected anti-starvation grants under sustained mixed contention"
        );
        assert!(
            fair.landing.completed > 0 && fifo.landing.completed > 0,
            "both schedulers should complete landings for direct wait comparison"
        );
        assert!(
            p_l_p50 < f_l_p50 && p_l_p90 < f_l_p90,
            "fair scheduler should reduce landing p50/p90 wait over FIFO (fair {p_l_p50}/{p_l_p90} vs fifo {f_l_p50}/{f_l_p90})"
        );
        assert!(
            fair.landing.expired <= fifo.landing.expired,
            "fair scheduler must not increase landing expiries"
        );
        assert!(
            fair.completed >= fifo.completed,
            "fair scheduler should match or exceed FIFO completed throughput ({} vs {})",
            fair.completed,
            fifo.completed
        );
        assert!(
            fair.implementation.completed > 0 && fair.implementation.expired == 0,
            "two-turn bound must prevent implementation starvation (completed={}, expired={})",
            fair.implementation.completed,
            fair.implementation.expired
        );
        assert_eq!(
            fair.idle_ms, 0,
            "backlogged single-slot resource must not waste idle capacity"
        );
    }

    #[test]
    fn proc_stat_reports_current_pgrp_and_start_ticks_and_rejects_recycled_pid() {
        let pid = std::process::id();
        let stat = read_proc_stat(pid).expect("current process has /proc/<pid>/stat");
        assert_eq!(Some(stat.start_ticks), proc_start_ticks(pid));
        // SAFETY: getpgrp has no memory arguments.
        let pgrp = unsafe { libc::getpgrp() };
        assert_eq!(stat.pgrp, pgrp);

        assert_eq!(
            verify_live_pid(pid, Some(stat.start_ticks)),
            ProcessVerify::AliveMatchingPid
        );
        assert!(matches!(
            verify_live_pid(pid, Some(stat.start_ticks.wrapping_add(1))),
            ProcessVerify::Mismatch(_)
        ));
        assert!(matches!(
            verify_live_pid(pid, None),
            ProcessVerify::Mismatch(_)
        ));
        assert_eq!(verify_live_pid(u32::MAX, Some(1)), ProcessVerify::Gone);

        // Spawn a child in its own process group to verify owned-group check.
        let mut group_child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let child_pid = group_child.id();
        let child_ticks = proc_start_ticks(child_pid).expect("child start ticks");
        assert_eq!(
            verify_owned_process_group(child_pid, Some(child_ticks)),
            ProcessVerify::AliveOwnedGroup { pgid: child_pid }
        );
        assert!(matches!(
            verify_owned_process_group(child_pid, Some(child_ticks.wrapping_add(7))),
            ProcessVerify::Mismatch(_)
        ));
        assert!(matches!(
            verify_owned_process_group(child_pid, None),
            ProcessVerify::Mismatch(_)
        ));
        let _ = group_child.kill();
        let _ = group_child.wait();
    }

    #[test]
    fn equivalent_rebind_preserves_arrival_seq_and_bypass_credit() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        let name = "unit-rebind-ok";
        let key = lock_key(name);
        let (lock_path, state_dir) = ensure_state_layout(&root, &key, name).unwrap();
        let _lock = open_regular_rw(&lock_path).unwrap();

        let tok1 = generate_ownership_token().unwrap();
        let work = "work-fingerprint-alpha".to_string();
        let mut r1 = synthetic_receipt(name, "adm-r1", Role::Implementation, 2);
        r1.owner.project = "/proj/alpha".to_string();
        r1.owner.change = "chg-1".to_string();
        r1.owner.gate = "unit".to_string();
        r1.work_key = Some(work.clone());
        r1.ownership_token_hash = Some(hash_ownership_token(&tok1));
        r1.bypass_count = Some(2);
        let r1_waiter_lock = hold_waiter_lock(&state_dir, "adm-r1");
        write_receipt(&state_dir, &r1).unwrap();

        let mut r_other = synthetic_receipt(name, "adm-other", Role::Implementation, 3);
        r_other.owner.project = "/proj/beta".to_string();
        r_other.owner.change = "chg-2".to_string();
        r_other.work_key = Some("work-other".to_string());
        let other_waiter_lock = hold_waiter_lock(&state_dir, "adm-other");
        write_receipt(&state_dir, &r_other).unwrap();

        let req = Request {
            name: name.to_string(),
            admission: Duration::from_secs(5),
            role: Role::Implementation,
            work_key: Some(work.clone()),
            rebind: Some(RebindToken {
                request_id: "adm-r1".to_string(),
                ownership_token: tok1.clone(),
                mode: RebindMode::RequireEquivalent,
            }),
            token_file: None,
        };
        let mut existing = read_all_receipts(&state_dir).unwrap();
        let preserved = apply_rebind_under_meta(
            &state_dir,
            &mut existing,
            &req,
            "adm-r2",
            &r1.owner,
            &work,
            req.rebind.as_ref().unwrap(),
        )
        .unwrap()
        .expect("equivalent rebind must preserve queue place");
        assert_eq!(preserved, (2, Some(2), "adm-r1".to_string()));

        // Previous receipt is superseded as cancelled("rebound"); old token cannot rebind again.
        let prev_disk = read_single_receipt(&state_dir, "adm-r1").unwrap();
        assert_eq!(prev_disk.state, State::Cancelled);
        assert_eq!(prev_disk.reason.as_deref(), Some("rebound"));
        assert_eq!(prev_disk.rebound_to.as_deref(), Some("adm-r2"));
        assert!(cancel_marker_path(&state_dir, "adm-r1").exists());

        let mut existing2 = read_all_receipts(&state_dir).unwrap();
        let replay_err = apply_rebind_under_meta(
            &state_dir,
            &mut existing2,
            &req,
            "adm-r3",
            &r1.owner,
            &work,
            req.rebind.as_ref().unwrap(),
        )
        .unwrap_err();
        assert!(
            replay_err.to_string().contains("not waiting"),
            "{replay_err:#}"
        );

        // Register R2 with preserved arrival_seq=2 and confirm it schedules ahead of adm-other (seq 3).
        let tok2 = generate_ownership_token().unwrap();
        let mut r2 = synthetic_receipt(name, "adm-r2", Role::Implementation, preserved.0);
        r2.owner = r1.owner.clone();
        r2.work_key = Some(work);
        r2.ownership_token_hash = Some(hash_ownership_token(&tok2));
        r2.bypass_count = preserved.1;
        r2.rebound_from = Some(preserved.2);
        let r2_waiter_lock = hold_waiter_lock(&state_dir, "adm-r2");
        write_receipt(&state_dir, &r2).unwrap();

        let (reconciled, _, _) =
            reconcile_on_disk(&state_dir, &lock_path, LockHolderProbe::ProbeFile).unwrap();
        let r2_pos = reconciled
            .iter()
            .find(|r| r.request_id == "adm-r2")
            .unwrap()
            .position;
        let other_pos = reconciled
            .iter()
            .find(|r| r.request_id == "adm-other")
            .unwrap()
            .position;
        assert_eq!(r2_pos, Some(1));
        assert_eq!(other_pos, Some(2));

        // Old token from R1 cannot cancel R2.
        let wrong_cancel =
            cancel_under_root(&root, name, "adm-r2", &tok1, &CancelOptions::default()).unwrap_err();
        assert!(
            wrong_cancel.to_string().contains("invalid ownership token"),
            "{wrong_cancel:#}"
        );

        drop(r1_waiter_lock);
        drop(r2_waiter_lock);
        drop(other_waiter_lock);
    }

    #[test]
    fn rebind_rejects_changed_work_owner_priority_and_wrong_token() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        let name = "unit-rebind-reject";
        let key = lock_key(name);
        let (lock_path, state_dir) = ensure_state_layout(&root, &key, name).unwrap();
        let _lock = open_regular_rw(&lock_path).unwrap();

        let tok = generate_ownership_token().unwrap();
        let tok_hash = hash_ownership_token(&tok);
        let work = "work-v1".to_string();
        let mut r1 = synthetic_receipt(name, "adm-orig", Role::Implementation, 2);
        r1.owner.project = "/proj/a".to_string();
        r1.owner.change = "chg-a".to_string();
        r1.owner.gate = "unit".to_string();
        r1.work_key = Some(work.clone());
        r1.ownership_token_hash = Some(tok_hash.clone());
        let r1_lock = hold_waiter_lock(&state_dir, "adm-orig");
        write_receipt(&state_dir, &r1).unwrap();

        let base_req = |role: Role, mode: RebindMode, token: String| Request {
            name: name.to_string(),
            admission: Duration::from_secs(5),
            role,
            work_key: Some(work.clone()),
            rebind: Some(RebindToken {
                request_id: "adm-orig".to_string(),
                ownership_token: token,
                mode,
            }),
            token_file: None,
        };

        // 1. Wrong token and public hash both refused.
        for bad_tok in ["tok-wrong".to_string(), tok_hash] {
            let req = base_req(Role::Implementation, RebindMode::RequireEquivalent, bad_tok);
            let mut existing = read_all_receipts(&state_dir).unwrap();
            let err = apply_rebind_under_meta(
                &state_dir,
                &mut existing,
                &req,
                "adm-new",
                &r1.owner,
                &work,
                req.rebind.as_ref().unwrap(),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("invalid ownership token"),
                "{err:#}"
            );
        }

        // 2. Different project, change, or gate -> refused even in FreshOnChange mode.
        for mut bad_owner in [r1.owner.clone(), r1.owner.clone(), r1.owner.clone()] {
            if bad_owner.project == "/proj/a" {
                static STEP: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                match STEP.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => bad_owner.project = "/proj/b".to_string(),
                    1 => bad_owner.change = "chg-b".to_string(),
                    _ => bad_owner.gate = "other".to_string(),
                }
            }
            for mode in [RebindMode::RequireEquivalent, RebindMode::FreshOnChange] {
                let req = base_req(Role::Implementation, mode, tok.clone());
                let mut existing = read_all_receipts(&state_dir).unwrap();
                let err = apply_rebind_under_meta(
                    &state_dir,
                    &mut existing,
                    &req,
                    "adm-new",
                    &bad_owner,
                    &work,
                    req.rebind.as_ref().unwrap(),
                )
                .unwrap_err();
                assert!(
                    err.to_string().contains("owner identity mismatch"),
                    "{err:#}"
                );
            }
        }

        // 3. Changed work fingerprint -> refused in strict mode, returns None (fresh admission) in FreshOnChange.
        let req_work_strict = base_req(
            Role::Implementation,
            RebindMode::RequireEquivalent,
            tok.clone(),
        );
        let mut existing = read_all_receipts(&state_dir).unwrap();
        let err = apply_rebind_under_meta(
            &state_dir,
            &mut existing,
            &req_work_strict,
            "adm-new",
            &r1.owner,
            "work-v2",
            req_work_strict.rebind.as_ref().unwrap(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("work fingerprint changed"),
            "{err:#}"
        );

        let req_work_fresh = base_req(Role::Implementation, RebindMode::FreshOnChange, tok.clone());
        let mut existing = read_all_receipts(&state_dir).unwrap();
        let res = apply_rebind_under_meta(
            &state_dir,
            &mut existing,
            &req_work_fresh,
            "adm-new",
            &r1.owner,
            "work-v2",
            req_work_fresh.rebind.as_ref().unwrap(),
        )
        .unwrap();
        assert_eq!(res, None, "changed work must require fresh admission");

        // 4. Changed priority/role (upgrade Implementation -> Landing or Acceptance) -> refused / fresh admission.
        for new_role in [Role::Landing, Role::Acceptance] {
            let req_prio_strict = base_req(new_role, RebindMode::RequireEquivalent, tok.clone());
            let mut existing = read_all_receipts(&state_dir).unwrap();
            let err = apply_rebind_under_meta(
                &state_dir,
                &mut existing,
                &req_prio_strict,
                "adm-new",
                &r1.owner,
                &work,
                req_prio_strict.rebind.as_ref().unwrap(),
            )
            .unwrap_err();
            assert!(err.to_string().contains("priority role changed"), "{err:#}");

            let req_prio_fresh = base_req(new_role, RebindMode::FreshOnChange, tok.clone());
            let mut existing = read_all_receipts(&state_dir).unwrap();
            let res = apply_rebind_under_meta(
                &state_dir,
                &mut existing,
                &req_prio_fresh,
                "adm-new",
                &r1.owner,
                &work,
                req_prio_fresh.rebind.as_ref().unwrap(),
            )
            .unwrap();
            assert_eq!(res, None, "changed priority must require fresh admission");
        }

        // Original waiting receipt must remain completely untouched after every refusal.
        let orig_after = read_single_receipt(&state_dir, "adm-orig").unwrap();
        assert_eq!(orig_after.state, State::Waiting);
        assert_eq!(orig_after.arrival_seq, 2);
        assert!(orig_after.cancel_requested.is_none());
        drop(r1_lock);
    }

    #[test]
    fn cancel_before_launch_prepared_waiter_never_acquires_lock() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        let name = "unit-cancel-before-launch";
        let key = lock_key(name);
        let (lock_path, state_dir) = ensure_state_layout(&root, &key, name).unwrap();
        let lock_file = open_regular_rw(&lock_path).unwrap();

        let tok = generate_ownership_token().unwrap();
        let mut r1 = synthetic_receipt(name, "adm-pre", Role::Implementation, 1);
        r1.ownership_token_hash = Some(hash_ownership_token(&tok));
        r1.work_key = Some("work-pre".to_string());
        let waiter_lock = hold_waiter_lock(&state_dir, "adm-pre");
        write_receipt(&state_dir, &r1).unwrap();

        // Cancel BEFORE entering acquire_wait_loop (even though the exclusive lock is completely free!).
        let report = cancel_under_root(
            &root,
            name,
            "adm-pre",
            &tok,
            &CancelOptions {
                project: Some(r1.owner.project.clone()),
                reason: Some("cancelled-before-launch".to_string()),
                wait: false,
            },
        )
        .unwrap();
        assert_eq!(report.outcome, CancelOutcome::Cancelled);
        assert_eq!(report.state, State::Cancelled);
        assert!(!report.held);

        let started = Instant::now();
        let cleanup = WaitingCleanup {
            state_dir: state_dir.clone(),
            lock_path: lock_path.clone(),
            request_id: "adm-pre".to_string(),
            waiter_lock: Some(waiter_lock.into_file()),
            started,
            active: true,
        };
        let req = Request {
            name: name.to_string(),
            admission: Duration::from_secs(5),
            role: Role::Implementation,
            work_key: Some("work-pre".to_string()),
            rebind: None,
            token_file: None,
        };
        let err = acquire_wait_loop(
            req,
            state_dir.clone(),
            lock_path.clone(),
            lock_file,
            r1,
            tok,
            "work-pre".to_string(),
            started,
            started + Duration::from_secs(5),
            cleanup,
            true,
        )
        .err()
        .expect("pre-cancelled request must never acquire the lock");
        let cancelled = err
            .downcast_ref::<Cancelled>()
            .expect("error must downcast to exclusive::Cancelled");
        assert_eq!(cancelled.request_id, "adm-pre");
        assert_eq!(cancelled.reason, "cancelled-before-launch");
        assert!(!probe_lock_held(&lock_path), "lock must remain unlocked");
    }

    #[test]
    fn cancel_refuses_recycled_pid_and_leaves_unrelated_process_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        let name = "unit-recycled-pid";
        let key = lock_key(name);
        let (lock_path, state_dir) = ensure_state_layout(&root, &key, name).unwrap();
        let mut lock_file = open_regular_rw(&lock_path).unwrap();
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );

        // Spawn an unrelated live process leading its own process group.
        let mut canary = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let canary_pid = canary.id();
        let canary_ticks = proc_start_ticks(canary_pid).expect("canary ticks");

        let tok = generate_ownership_token().unwrap();
        let mut r1 = synthetic_receipt(name, "adm-recycled", Role::Implementation, 1);
        r1.state = State::Admitted;
        r1.position = Some(0);
        r1.admitted_at = Some(rfc3339_now());
        r1.ownership_token_hash = Some(hash_ownership_token(&tok));
        r1.holder_process = Some(HolderProcess {
            holder_pid: Some(std::process::id()),
            holder_start_ticks: proc_start_ticks(std::process::id()),
            command_pgid: Some(canary_pid),
            command_start_ticks: Some(canary_ticks.wrapping_add(1)),
        });
        write_lock_owner(&mut lock_file, &r1).unwrap();
        write_receipt(&state_dir, &r1).unwrap();

        let err = cancel_under_root(&root, name, "adm-recycled", &tok, &CancelOptions::default())
            .unwrap_err();
        assert!(
            err.to_string().contains("start ticks mismatch")
                && err.to_string().contains("recycled"),
            "{err:#}"
        );

        // Canary process MUST still be alive and untouched, and lock MUST remain held.
        assert!(
            canary.try_wait().unwrap().is_none(),
            "unrelated canary was killed!"
        );
        assert!(
            probe_lock_held(&lock_path),
            "lock must not be broken on refusal"
        );
        let after = read_single_receipt(&state_dir, "adm-recycled").unwrap();
        assert_eq!(after.state, State::Admitted);
        assert!(after.cancel_requested.is_none());

        let _ = canary.kill();
        let _ = canary.wait();
        drop(lock_file);
    }

    #[test]
    fn cancel_refuses_wrong_token_and_double_cancel_leaves_successor_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("exclusive");
        let name = "unit-double-cancel";
        let key = lock_key(name);
        let (lock_path, state_dir) = ensure_state_layout(&root, &key, name).unwrap();
        let mut lock_file = open_regular_rw(&lock_path).unwrap();

        let tok1 = generate_ownership_token().unwrap();
        let mut r1 = synthetic_receipt(name, "adm-1", Role::Implementation, 1);
        r1.ownership_token_hash = Some(hash_ownership_token(&tok1));
        let r1_lock = hold_waiter_lock(&state_dir, "adm-1");
        write_receipt(&state_dir, &r1).unwrap();

        // Wrong token and public hash are refused.
        for bad in ["tok-bogus".to_string(), hash_ownership_token(&tok1)] {
            let err = cancel_under_root(&root, name, "adm-1", &bad, &CancelOptions::default())
                .unwrap_err();
            assert!(
                err.to_string().contains("invalid ownership token"),
                "{err:#}"
            );
        }

        // First cancel succeeds.
        let first =
            cancel_under_root(&root, name, "adm-1", &tok1, &CancelOptions::default()).unwrap();
        assert_eq!(first.outcome, CancelOutcome::Cancelled);
        assert_eq!(first.state, State::Cancelled);
        drop(r1_lock);

        // Now successor adm-2 acquires and holds the exclusive lock.
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let tok2 = generate_ownership_token().unwrap();
        let mut r2 = synthetic_receipt(name, "adm-2", Role::Implementation, 2);
        r2.state = State::Admitted;
        r2.position = Some(0);
        r2.admitted_at = Some(rfc3339_now());
        r2.ownership_token_hash = Some(hash_ownership_token(&tok2));
        write_lock_owner(&mut lock_file, &r2).unwrap();
        write_receipt(&state_dir, &r2).unwrap();

        // Double cancel on adm-1 is idempotent and leaves adm-2 completely untouched.
        let second =
            cancel_under_root(&root, name, "adm-1", &tok1, &CancelOptions::default()).unwrap();
        assert_eq!(second.outcome, CancelOutcome::AlreadyCancelled);
        assert_eq!(second.state, State::Cancelled);
        assert!(second.held);
        assert!(second.signalled_pgid.is_none());

        let r2_after = read_single_receipt(&state_dir, "adm-2").unwrap();
        assert_eq!(r2_after.state, State::Admitted);
        assert!(r2_after.cancel_requested.is_none());
        assert!(probe_lock_held(&lock_path));
        drop(lock_file);
    }
}
