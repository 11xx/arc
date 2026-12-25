use super::*;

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

pub(super) fn cancel_under_root(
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
