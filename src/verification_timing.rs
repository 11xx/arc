//! Observations of a command, separate from admission and preparation.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VerificationTiming {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_cpu_ms: Option<Box<u64>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub work_copied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_conditions: Option<Box<crate::gate_work::Conditions>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_tree: Option<Box<crate::gate_work::Tree>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_cpu: Option<Box<crate::gate_work::Host>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_busy_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_capacity_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_identity: Option<Box<crate::gate_work::Identity>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_reference: Option<Box<crate::gate_work::Reference>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confinement: Option<Box<crate::confinement::Receipt>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_timings: Option<Box<crate::check_timings::Receipt>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrent_batch: Option<crate::gate_concurrency::Receipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_limit_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_limit_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_at_run: Option<Box<crate::gate_budget::BudgetJudgement>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_user_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_system_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_average: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_count: Option<u64>,
}

/// The holder's command observations. Its own CPU is excluded.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct CommandReport {
    #[serde(default)]
    pub stopped: bool,
    #[serde(default)]
    pub exiting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_pgid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_start_ticks: Option<u64>,
    pub started_ns: Option<u64>,
    pub status: Option<i32>,
    pub timing: VerificationTiming,
}

pub(crate) fn monotonic_ns() -> Option<u64> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes the supplied timespec on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, time.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: clock_gettime succeeded.
    let time = unsafe { time.assume_init() };
    u64::try_from(time.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(time.tv_nsec).ok()?)
}

pub(crate) fn host_at_start() -> VerificationTiming {
    let mut load = [0.0; 3];
    // SAFETY: getloadavg writes at most three doubles into this array;
    // sysconf takes no borrowed memory.
    let (loads, cores) = unsafe {
        (
            libc::getloadavg(load.as_mut_ptr(), 3),
            libc::sysconf(libc::_SC_NPROCESSORS_ONLN),
        )
    };
    VerificationTiming {
        load_average: (loads == 3).then_some(load),
        core_count: u64::try_from(cores).ok().filter(|cores| *cores > 0),
        ..Default::default()
    }
}

/// Reap one child, including usage of descendants that child waited for.
pub(crate) fn wait_usage(pid: i32, flags: i32) -> std::io::Result<Option<(i32, u64, u64)>> {
    loop {
        let mut status = 0;
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: wait4 initializes status and usage when it returns a PID.
        let waited = unsafe { libc::wait4(pid, &mut status, flags, usage.as_mut_ptr()) };
        if waited > 0 {
            // SAFETY: wait4 returned a child PID.
            let usage = unsafe { usage.assume_init() };
            let micros =
                |time: libc::timeval| (time.tv_sec as u64) * 1_000_000 + time.tv_usec as u64;
            return Ok(Some((
                status,
                micros(usage.ru_utime),
                micros(usage.ru_stime),
            )));
        }
        if waited == 0 {
            return Ok(None);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Distinct package/core pairs exposed by the host; absent without topology data.
pub(crate) fn physical_core_count() -> Option<usize> {
    let text = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    let mut cores = std::collections::BTreeSet::new();
    for processor in text.split("\n\n").filter(|block| !block.trim().is_empty()) {
        let fields = processor
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.trim(), value.trim()))
            .collect::<std::collections::BTreeMap<_, _>>();
        cores.insert((
            fields.get("physical id")?.parse::<u64>().ok()?,
            fields.get("core id")?.parse::<u64>().ok()?,
        ));
    }
    (!cores.is_empty()).then_some(cores.len())
}

fn is_false(value: &bool) -> bool {
    !value
}

/// Monotonic start offset and elapsed duration (in milliseconds) of one landing
/// stage, anchored to the landing invocation's monotonic origin via
/// `CLOCK_MONOTONIC`. Never inferred from wall clocks or file timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSpan {
    pub start_offset_ms: u64,
    pub elapsed_ms: u64,
}

/// How the landing's verification stage was satisfied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerificationStageKind {
    /// Every required gate executed during this landing.
    Executed,
    /// Every required gate was satisfied by prior evidence without running a
    /// gate command during this landing.
    Reused,
    /// Some required gates were reused and others executed during this landing.
    Mixed,
    /// No gates were required for this landing.
    NoneRequired,
}

/// Breakdown of the verification/reuse stage during a landing, distinguishing
/// admission wait, preparation, and command execution without inflating totals
/// when checks run concurrently.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VerificationStageTimings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<VerificationStageKind>,
    /// Monotonic wall-clock span of the verification/reuse stage itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<StageSpan>,
    /// Non-overlapping monotonic time spent waiting for gate/slot admission
    /// inside this stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_ms: Option<u64>,
    /// Non-overlapping monotonic time spent preparing checkouts or warm storage
    /// inside this stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_ms: Option<u64>,
    /// Non-overlapping monotonic time spent executing gate commands inside this
    /// stage (`0` when all required gates were reused).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_ms: Option<u64>,
    /// Required gates executed during this landing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_gates: Option<u64>,
    /// Required gates satisfied by reuse during this landing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_gates: Option<u64>,
}

impl VerificationStageTimings {
    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.span.is_none()
            && self.admission_ms.is_none()
            && self.prepare_ms.is_none()
            && self.run_ms.is_none()
            && self.executed_gates.is_none()
            && self.reused_gates.is_none()
    }
}

/// Monotonic stage timings observed during one `arc land` or `arc land --together`
/// completion. Every stage is optional: `None` preserves an honest gap (legacy
/// records, interrupted landings, partial movement, hooks running after
/// publication, or push work Arc did not observe).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LandingStageTimings {
    /// Time spent acquiring landing locks (authority, target, graph,
    /// transition, repository events, slot exclusive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_wait: Option<StageSpan>,
    /// Verification or reuse stage timing, distinguishing admission,
    /// preparation, execution, and reuse without inflating concurrent runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationStageTimings>,
    /// Atomic Git ref update (and target merge/fast-forward ref advancement)
    /// observed before closure publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_update: Option<StageSpan>,
    /// Pre-publication hook work directly executed and observed by Arc. Hooks
    /// running after publication stay `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<StageSpan>,
    /// Push work actually observed by Arc; `None` whenever Arc did not perform
    /// or observe a push.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<StageSpan>,
}

impl LandingStageTimings {
    pub fn is_empty(&self) -> bool {
        self.lock_wait.is_none()
            && self
                .verification
                .as_ref()
                .is_none_or(VerificationStageTimings::is_empty)
            && self.ref_update.is_none()
            && self.hooks.is_none()
            && self.push.is_none()
    }

    #[allow(dead_code)]
    pub fn lock_wait_ms(&self) -> Option<u64> {
        self.lock_wait.map(|span| span.elapsed_ms)
    }

    #[allow(dead_code)]
    pub fn verification_ms(&self) -> Option<u64> {
        self.verification
            .as_ref()
            .and_then(|stage| stage.span.map(|span| span.elapsed_ms))
    }

    #[allow(dead_code)]
    pub fn verification_reused(&self) -> Option<bool> {
        match self.verification.as_ref().and_then(|stage| stage.kind) {
            Some(VerificationStageKind::Reused) => Some(true),
            Some(VerificationStageKind::Executed | VerificationStageKind::Mixed) => Some(false),
            Some(VerificationStageKind::NoneRequired) | None => None,
        }
    }

    #[allow(dead_code)]
    pub fn ref_update_ms(&self) -> Option<u64> {
        self.ref_update.map(|span| span.elapsed_ms)
    }

    #[allow(dead_code)]
    pub fn hooks_ms(&self) -> Option<u64> {
        self.hooks.map(|span| span.elapsed_ms)
    }

    #[allow(dead_code)]
    pub fn push_ms(&self) -> Option<u64> {
        self.push.map(|span| span.elapsed_ms)
    }
}

/// Convert a single monotonic `(start_ns, end_ns)` interval anchored at
/// `origin_ns` into a millisecond [`StageSpan`]. Returns `None` if any clock
/// reading is missing or non-monotonic.
pub(crate) fn span_from_ns(
    origin_ns: Option<u64>,
    start_ns: Option<u64>,
    end_ns: Option<u64>,
) -> Option<StageSpan> {
    let origin = origin_ns?;
    let start = start_ns?;
    let end = end_ns?;
    let start_offset_ns = start.checked_sub(origin)?;
    let elapsed_ns = end.checked_sub(start)?;
    Some(StageSpan {
        start_offset_ms: start_offset_ns / 1_000_000,
        elapsed_ms: elapsed_ns / 1_000_000,
    })
}

/// Merge overlapping monotonic nanosecond intervals into non-overlapping union
/// duration (in milliseconds). Overlapping intervals never inflate totals.
pub(crate) fn merged_elapsed_ms(intervals: &[(u64, u64)]) -> Option<u64> {
    let mut valid: Vec<(u64, u64)> = intervals
        .iter()
        .copied()
        .filter(|(start, end)| end >= start)
        .collect();
    if valid.is_empty() {
        return None;
    }
    valid.sort_unstable_by_key(|&(start, end)| (start, end));
    let mut total_ns: u128 = 0;
    let mut current = valid[0];
    for (start, end) in valid.into_iter().skip(1) {
        if start <= current.1 {
            current.1 = current.1.max(end);
        } else {
            total_ns += u128::from(current.1 - current.0);
            current = (start, end);
        }
    }
    total_ns += u128::from(current.1 - current.0);
    u64::try_from(total_ns / 1_000_000).ok()
}

/// Merge overlapping monotonic nanosecond intervals into a [`StageSpan`]
/// anchored at `origin_ns`.
pub(crate) fn merge_intervals_ms(
    origin_ns: Option<u64>,
    intervals: &[(u64, u64)],
) -> Option<StageSpan> {
    let origin = origin_ns?;
    let first_start = intervals
        .iter()
        .copied()
        .filter(|(start, end)| end >= start)
        .map(|(start, _)| start)
        .min()?;
    let start_offset_ns = first_start.checked_sub(origin)?;
    let elapsed_ms = merged_elapsed_ms(intervals)?;
    Some(StageSpan {
        start_offset_ms: start_offset_ns / 1_000_000,
        elapsed_ms,
    })
}

/// Monotonic intervals observed during one gate execution, kept in memory so
/// concurrent gate runs can be merged by interval union without inflating
/// landing stage totals.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GateRunIntervals {
    pub admission: Option<(u64, u64)>,
    pub prepare: Option<(u64, u64)>,
    pub run: Option<(u64, u64)>,
}

/// In-memory accumulator for one landing's verification/reuse stage.
#[derive(Debug, Clone, Default)]
pub(crate) struct VerificationStageCollector {
    origin_ns: Option<u64>,
    stage_start_ns: Option<u64>,
    stage_end_ns: Option<u64>,
    admission: Vec<(u64, u64)>,
    prepare: Vec<(u64, u64)>,
    run: Vec<(u64, u64)>,
    hooks: Vec<(u64, u64)>,
    executed_gates: u64,
    reused_gates: u64,
}

impl VerificationStageCollector {
    pub(crate) fn new(origin_ns: Option<u64>) -> Self {
        Self {
            origin_ns,
            ..Self::default()
        }
    }

    pub(crate) fn begin(&mut self) {
        if self.stage_start_ns.is_none() {
            self.stage_start_ns = monotonic_ns();
        }
    }

    pub(crate) fn end(&mut self) {
        self.stage_end_ns = monotonic_ns();
    }

    pub(crate) fn record_admission(&mut self, start_ns: Option<u64>, end_ns: Option<u64>) {
        if let (Some(start), Some(end)) = (start_ns, end_ns) {
            if end >= start {
                self.admission.push((start, end));
            }
        }
    }

    pub(crate) fn record_prepare(&mut self, start_ns: Option<u64>, end_ns: Option<u64>) {
        if let (Some(start), Some(end)) = (start_ns, end_ns) {
            if end >= start {
                self.prepare.push((start, end));
            }
        }
    }

    pub(crate) fn record_run(&mut self, start_ns: Option<u64>, end_ns: Option<u64>) {
        if let (Some(start), Some(end)) = (start_ns, end_ns) {
            if end >= start {
                self.run.push((start, end));
            }
        }
    }

    pub(crate) fn record_gate_intervals(&mut self, intervals: GateRunIntervals) {
        if let Some((start, end)) = intervals.admission {
            self.record_admission(Some(start), Some(end));
        }
        if let Some((start, end)) = intervals.prepare {
            self.record_prepare(Some(start), Some(end));
        }
        if let Some((start, end)) = intervals.run {
            self.record_run(Some(start), Some(end));
        }
    }

    pub(crate) fn record_hook(&mut self, start_ns: Option<u64>, end_ns: Option<u64>) {
        if let (Some(start), Some(end)) = (start_ns, end_ns) {
            if end >= start {
                self.hooks.push((start, end));
            }
        }
    }

    pub(crate) fn add_executed(&mut self, count: u64) {
        self.executed_gates = self.executed_gates.saturating_add(count);
    }

    pub(crate) fn add_reused(&mut self, count: u64) {
        self.reused_gates = self.reused_gates.saturating_add(count);
    }

    pub(crate) fn hook_intervals(&self) -> &[(u64, u64)] {
        &self.hooks
    }

    pub(crate) fn finish_verification(&self) -> Option<VerificationStageTimings> {
        let span = span_from_ns(self.origin_ns, self.stage_start_ns, self.stage_end_ns);
        let kind = match (self.executed_gates, self.reused_gates) {
            (0, 0) => VerificationStageKind::NoneRequired,
            (e, 0) if e > 0 => VerificationStageKind::Executed,
            (0, r) if r > 0 => VerificationStageKind::Reused,
            _ => VerificationStageKind::Mixed,
        };
        let stage_observed = span.is_some();
        let admission_ms =
            merged_elapsed_ms(&self.admission).or_else(|| stage_observed.then_some(0));
        let prepare_ms = merged_elapsed_ms(&self.prepare).or_else(|| stage_observed.then_some(0));
        // Only report `0` for `run_ms` when no gate was executed; if a gate ran
        // without a monotonic observation, leave `run_ms` absent rather than
        // claiming zero.
        let run_ms = merged_elapsed_ms(&self.run)
            .or_else(|| (stage_observed && self.executed_gates == 0).then_some(0));
        let timings = VerificationStageTimings {
            kind: Some(kind),
            span,
            admission_ms,
            prepare_ms,
            run_ms,
            executed_gates: Some(self.executed_gates),
            reused_gates: Some(self.reused_gates),
        };
        (!timings.is_empty()).then_some(timings)
    }
}

/// In-memory accumulator for one `arc land` or `arc land --together` attempt.
#[derive(Debug, Clone, Default)]
pub(crate) struct LandingStageRecorder {
    origin_ns: Option<u64>,
    lock_intervals: Vec<(u64, u64)>,
    verification: Option<VerificationStageTimings>,
    ref_update: Option<StageSpan>,
    hook_intervals: Vec<(u64, u64)>,
    push_intervals: Vec<(u64, u64)>,
}

impl LandingStageRecorder {
    pub(crate) fn new() -> Self {
        Self::with_origin(monotonic_ns())
    }

    pub(crate) fn with_origin(origin_ns: Option<u64>) -> Self {
        Self {
            origin_ns,
            ..Self::default()
        }
    }

    pub(crate) fn origin_ns(&self) -> Option<u64> {
        self.origin_ns
    }

    pub(crate) fn time_lock<T>(&mut self, acquire: impl FnOnce() -> T) -> T {
        let start = monotonic_ns();
        let result = acquire();
        let end = monotonic_ns();
        self.record_lock_interval(start, end);
        result
    }

    pub(crate) fn record_lock_interval(&mut self, start_ns: Option<u64>, end_ns: Option<u64>) {
        if let (Some(start), Some(end)) = (start_ns, end_ns) {
            if end >= start {
                self.lock_intervals.push((start, end));
            }
        }
    }

    pub(crate) fn has_verification(&self) -> bool {
        self.verification.is_some()
    }

    pub(crate) fn set_verification(&mut self, verification: Option<VerificationStageTimings>) {
        self.verification = verification;
    }

    pub(crate) fn record_ref_update(&mut self, start_ns: Option<u64>, end_ns: Option<u64>) {
        self.ref_update = span_from_ns(self.origin_ns, start_ns, end_ns);
    }

    pub(crate) fn record_hook_interval(&mut self, start_ns: Option<u64>, end_ns: Option<u64>) {
        if let (Some(start), Some(end)) = (start_ns, end_ns) {
            if end >= start {
                self.hook_intervals.push((start, end));
            }
        }
    }

    pub(crate) fn extend_hook_intervals(&mut self, intervals: &[(u64, u64)]) {
        for &(start, end) in intervals {
            self.record_hook_interval(Some(start), Some(end));
        }
    }

    pub(crate) fn build(&self) -> Option<LandingStageTimings> {
        let timings = LandingStageTimings {
            lock_wait: merge_intervals_ms(self.origin_ns, &self.lock_intervals),
            verification: self.verification.clone(),
            ref_update: self.ref_update,
            hooks: merge_intervals_ms(self.origin_ns, &self.hook_intervals),
            push: merge_intervals_ms(self.origin_ns, &self.push_intervals),
        };
        (!timings.is_empty()).then_some(timings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// Claim: concurrent overlapping monotonic intervals merge by union rather
    /// than summing, so parallel gate runs never inflate stage elapsed totals.
    /// Rejects summing per-worker durations directly.
    #[test]
    fn concurrent_intervals_do_not_inflate_stage_totals() {
        let origin = 1_000 * MS;
        let intervals = [
            (origin + 100 * MS, origin + 400 * MS),
            (origin + 150 * MS, origin + 450 * MS),
            (origin + 200 * MS, origin + 300 * MS),
        ];
        assert_eq!(merged_elapsed_ms(&intervals), Some(350));
        assert_eq!(
            merge_intervals_ms(Some(origin), &intervals),
            Some(StageSpan {
                start_offset_ms: 100,
                elapsed_ms: 350,
            })
        );
    }

    /// Claim: disjoint intervals sum accurately while keeping the earliest
    /// monotonic start offset, and missing or inverted readings stay `None`.
    #[test]
    fn disjoint_intervals_and_gaps_preserve_monotonic_facts() {
        let origin = 500 * MS;
        let intervals = [
            (origin + 300 * MS, origin + 450 * MS),
            (origin + 50 * MS, origin + 120 * MS),
        ];
        assert_eq!(
            merge_intervals_ms(Some(origin), &intervals),
            Some(StageSpan {
                start_offset_ms: 50,
                elapsed_ms: 220,
            })
        );
        assert_eq!(span_from_ns(None, Some(origin), Some(origin + MS)), None);
        assert_eq!(
            span_from_ns(Some(origin), Some(origin + 5 * MS), Some(origin + 2 * MS)),
            None
        );
        assert_eq!(
            span_from_ns(Some(origin), Some(origin - MS), Some(origin + MS)),
            None
        );
        assert_eq!(merged_elapsed_ms(&[]), None);
    }

    /// Claim: empty landing stage timings serialize with all optional stages
    /// omitted and deserialize cleanly from legacy empty objects without
    /// fabricating durations.
    #[test]
    fn empty_stage_timings_preserve_gaps_across_serde() {
        let empty = LandingStageTimings::default();
        assert!(empty.is_empty());
        assert_eq!(serde_json::to_string(&empty).unwrap(), "{}");
        let parsed: LandingStageTimings = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, empty);
        assert_eq!(parsed.lock_wait_ms(), None);
        assert_eq!(parsed.verification_ms(), None);
        assert_eq!(parsed.verification_reused(), None);
        assert_eq!(parsed.ref_update_ms(), None);
        assert_eq!(parsed.hooks_ms(), None);
        assert_eq!(parsed.push_ms(), None);
    }
}
