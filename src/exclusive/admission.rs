use super::*;

pub(super) struct WaitingCleanup {
    pub(super) state_dir: PathBuf,
    pub(super) lock_path: PathBuf,
    pub(super) request_id: String,
    pub(super) waiter_lock: Option<File>,
    pub(super) started: Instant,
    pub(super) active: bool,
}

impl WaitingCleanup {
    pub(super) fn disarm(&mut self) {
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
pub(super) fn apply_rebind_under_meta(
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
pub(super) fn acquire_wait_loop(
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
