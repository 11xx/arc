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
            static STEP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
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
        err.to_string().contains("start ticks mismatch") && err.to_string().contains("recycled"),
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
        let err =
            cancel_under_root(&root, name, "adm-1", &bad, &CancelOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("invalid ownership token"),
            "{err:#}"
        );
    }

    // First cancel succeeds.
    let first = cancel_under_root(&root, name, "adm-1", &tok1, &CancelOptions::default()).unwrap();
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
    let second = cancel_under_root(&root, name, "adm-1", &tok1, &CancelOptions::default()).unwrap();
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
