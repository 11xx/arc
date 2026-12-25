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

mod admission;
mod cancellation;
mod inspection;
mod layout;
mod process;
mod schedule;
mod waiting;
pub use admission::*;
pub use cancellation::*;
pub use inspection::*;
pub(crate) use layout::*;
pub(crate) use process::*;
use schedule::*;
use waiting::*;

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
mod tests;
