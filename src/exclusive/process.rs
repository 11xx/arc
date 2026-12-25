use super::*;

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

pub(super) fn generate_ownership_token() -> Result<String> {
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

pub(super) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub(super) fn verify_ownership_token(receipt: &Receipt, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let Some(expected) = receipt.ownership_token_hash.as_deref() else {
        return false;
    };
    let actual = hash_ownership_token(token);
    constant_time_eq(actual.as_bytes(), expected.as_bytes())
}

pub(super) fn default_work_key(project: &str, change: &str, gate: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"arc-exclusive-work-default/1\0");
    digest.update(project.as_bytes());
    digest.update([0]);
    digest.update(change.as_bytes());
    digest.update([0]);
    digest.update(gate.as_bytes());
    hex::encode(digest.finalize())
}

pub(super) fn write_cancel_marker(state_dir: &Path, request_id: &str) {
    let dir = cancels_dir(state_dir);
    let _ = ensure_safe_dir(&dir);
    let _ = write_atomic_file(&cancel_marker_path(state_dir, request_id), b"1");
}

pub(super) fn remove_cancel_marker(state_dir: &Path, request_id: &str) {
    let _ = fs::remove_file(cancel_marker_path(state_dir, request_id));
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProcessVerify {
    AliveOwnedGroup { pgid: u32 },
    AliveMatchingPid,
    Gone,
    Mismatch(String),
}

pub(super) fn verify_owned_process_group(
    pgid: u32,
    expected_start_ticks: Option<u64>,
) -> ProcessVerify {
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

pub(super) fn verify_live_pid(pid: u32, expected_start_ticks: Option<u64>) -> ProcessVerify {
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

pub(super) fn read_single_receipt(state_dir: &Path, request_id: &str) -> Option<Receipt> {
    let file = open_existing_regular_ro(&receipt_path(state_dir, request_id)).ok()??;
    let mut bytes = Vec::new();
    file.take(65536).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice::<Receipt>(&bytes).ok()
}

pub(super) fn check_receipt_cancelled(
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

pub(super) fn record_holder_process(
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

pub(super) fn write_ownership_ticket(path: &Path, ticket: &OwnershipTicket) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec_pretty(ticket)?;
    write_atomic_file(path, &bytes)
}

pub(super) fn resolve_token_file_path(explicit: Option<&PathBuf>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.clone());
    }
    std::env::var_os(ENV_TOKEN_FILE)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub(super) fn resolve_rebind_request(
    explicit: Option<&RebindToken>,
) -> Result<Option<RebindToken>> {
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

pub(super) fn is_process_alive(pid: u32, expected_start_ticks: Option<u64>) -> bool {
    let Some(live_ticks) = proc_start_ticks(pid) else {
        return false;
    };
    match expected_start_ticks {
        Some(recorded) => live_ticks == recorded,
        None => true,
    }
}

pub(super) fn is_waiter_alive(state_dir: &Path, receipt: &Receipt) -> bool {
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
