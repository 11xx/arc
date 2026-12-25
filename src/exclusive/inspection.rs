use super::*;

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

pub(super) fn inspect_key(root: &Path, key: &str, known_name: Option<&str>) -> Result<LockStatus> {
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
