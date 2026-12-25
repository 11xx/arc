use super::*;

pub(super) struct MetaLock(File);

impl Drop for MetaLock {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

pub(super) fn lock_meta_exclusive(state_dir: &Path) -> Result<MetaLock> {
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

pub(super) fn lock_meta_shared_if_exists(state_dir: &Path) -> Result<Option<MetaLock>> {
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

pub(super) fn next_arrival_seq(state_dir: &Path) -> Result<u64> {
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

pub(super) fn default_max_priority_bypasses() -> u32 {
    MAX_PRIORITY_BYPASSES
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FairnessState {
    #[serde(default)]
    pub(super) consecutive_priority_bypasses: u32,
    #[serde(default = "default_max_priority_bypasses")]
    pub(super) max_priority_bypasses: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_bypass_arrival_seq: Option<u64>,
    #[serde(default)]
    pub(super) total_priority_bypasses: u64,
    #[serde(default)]
    pub(super) total_anti_starvation_grants: u64,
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
    pub(super) fn status(&self) -> FairnessStatus {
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

pub(super) fn read_fairness_state(state_dir: &Path) -> FairnessState {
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

pub(super) fn write_fairness_state(state_dir: &Path, fairness: &FairnessState) -> Result<()> {
    let bytes = serde_json::to_vec(fairness)?;
    write_atomic_file(&fairness_path(state_dir), &bytes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScheduleEntry {
    pub(super) index: usize,
    pub(super) role: Role,
    pub(super) arrival_seq: u64,
    pub(super) request_id: String,
}

impl ScheduleEntry {
    pub(super) fn from_receipt(index: usize, receipt: &Receipt) -> Self {
        Self {
            index,
            role: receipt.role,
            arrival_seq: receipt.arrival_seq,
            request_id: receipt.request_id.clone(),
        }
    }
}

pub(super) fn arrival_order(a: &ScheduleEntry, b: &ScheduleEntry) -> std::cmp::Ordering {
    a.arrival_seq
        .cmp(&b.arrival_seq)
        .then_with(|| a.request_id.cmp(&b.request_id))
}

pub(super) fn priority_order(a: &ScheduleEntry, b: &ScheduleEntry) -> std::cmp::Ordering {
    a.role
        .priority_rank()
        .cmp(&b.role.priority_rank())
        .then_with(|| arrival_order(a, b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SelectedTurn {
    pub(super) index: usize,
    pub(super) priority_bypass: bool,
    pub(super) anti_starvation: bool,
}

/// Select the next eligible waiter under role priority (`landing > acceptance >
/// implementation`, FIFO within class) with the two-turn anti-starvation bound.
pub(super) fn select_next_turn(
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
pub(super) fn compute_schedule(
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
pub(super) fn normalize_fairness(fairness: &mut FairnessState, live_waiters: &[&Receipt]) -> bool {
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

pub(super) fn apply_admission_fairness(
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
