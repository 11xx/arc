//! Read-only observation, deduplication, grouping, and landing-evidence
//! reconstruction for measured gate executions and budget overruns.
//!
//! Each real command execution is keyed by its issuing repository and immutable
//! execution identity (`run_id`, falling back to `event_id` on legacy records
//! while recording the absence as an explicit unknown). Reuse events, imported
//! duplicate receipts, publication retries (`work_copied`), and shared
//! multi-member landings never multiply execution counts while retaining every
//! affected change and verified integration link.
//!
//! Integrations that lack a direct receipt-ID authorization link (asserted
//! integrations, legacy closed integrations, legacy `change-integrated` events
//! without an authorization basis, or links pointing to absent receipts) are
//! surfaced as explicit join gaps rather than guessed onto a verification
//! receipt. Failed commands, timeouts, attestations, not-admitted runs, and
//! speculative, abandoned, provisional, or interrupted landing attempts stay
//! excluded from successful pass and landing counts.

use crate::gate_budget::{
    BudgetAcceptanceBasis, BudgetJudgement, BudgetMode, BudgetSource, BudgetVerdict,
};
use crate::model::{
    Closure, Event, GateBudgetAuthorization, GateEvent, LandingMembership, Payload, VerifyResult,
};
#[cfg(test)]
use crate::store::LedgerRead;
use crate::verification_timing::VerificationTiming;
#[cfg(test)]
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Policy mode governing a comparable gate group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PolicyMode {
    /// Existing unmarked / strict budget enforcement.
    LegacyStrict,
    /// Advisory time target on ordinary integration.
    Advisory,
    /// Explicitly hard performance limit.
    Hard,
}

impl PolicyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyMode::LegacyStrict => "legacy-strict",
            PolicyMode::Advisory => "advisory",
            PolicyMode::Hard => "hard",
        }
    }
}

impl From<BudgetMode> for PolicyMode {
    fn from(mode: BudgetMode) -> Self {
        match mode {
            BudgetMode::Legacy => Self::LegacyStrict,
            BudgetMode::Advisory => Self::Advisory,
            BudgetMode::Hard => Self::Hard,
        }
    }
}

/// Number of unexplained advisory-overrun landed trees in the recent window
/// that escalates an active performance item to a priority warning (D5).
pub const PRIORITY_UNEXPLAINED_THRESHOLD: usize = 3;
/// Number of distinct landed trees forming the recurrence sliding window (D5).
pub const RECENT_LANDED_TREE_WINDOW: usize = 10;
/// Number of successive distinct landed trees within target required to mark
/// an active performance item recovered (D6).
pub const RECOVERY_CONSECUTIVE_TREES: usize = 5;

/// Snapshot of a currently declared gate used to label replaced historical
/// groups without modifying historical observations (D4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentDeclaration {
    pub declaration_digest: String,
    pub command_digest: String,
    pub budget_ms: Option<u64>,
    pub policy_mode: PolicyMode,
}

impl CurrentDeclaration {
    pub fn from_gate(gate: &crate::gates::Gate) -> Self {
        let declaration_digest = crate::gates::coverage_identity(gate)
            .unwrap_or_else(|| crate::gates::declaration_identity(gate));
        let command_digest = sha256_digest(gate.command.as_bytes());
        Self {
            declaration_digest,
            command_digest,
            budget_ms: gate.effective_budget(),
            policy_mode: PolicyMode::from(gate.effective_budget_mode()),
        }
    }

    fn matches_group(&self, key: &GroupKey) -> bool {
        if self.budget_ms != Some(key.budget_ms) || self.policy_mode != key.policy_mode {
            return false;
        }
        match key.declaration_source {
            DeclarationSource::CommandDigest => self.command_digest == key.command_digest,
            DeclarationSource::Declaration | DeclarationSource::WorkIdentity => {
                self.declaration_digest == key.declaration_digest
                    || self.command_digest == key.command_digest
            }
        }
    }
}

/// Lifecycle state of a derived comparable-gate performance item (D4–D6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PerformanceItemState {
    Active,
    Recovered,
}

impl PerformanceItemState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Recovered => "recovered",
        }
    }
}

/// Visibility-only priority escalation reason for an active performance item (D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PriorityReason {
    /// At least 3 of the last 10 distinct landed trees used an advisory overrun
    /// without a recorded busy-host explanation.
    RecurringUnexplained,
    /// A single advisory-overrun landing in the current active spell reached at
    /// least twice the declared target (`run_ms >= 2 * budget_ms`).
    DoubleTargetRun,
}

impl PriorityReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RecurringUnexplained => "recurring-unexplained",
            Self::DoubleTargetRun => "double-target-run",
        }
    }
}

/// One typed, recoverable performance item derived from receipts and landing
/// authorization records for a comparable gate group (D4–D6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerformanceItem {
    pub key: GroupKey,
    pub command: String,
    pub state: PerformanceItemState,
    #[serde(default, skip_serializing_if = "is_false")]
    pub replaced: bool,
    pub priority: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub priority_reasons: Vec<PriorityReason>,
    pub opened_at: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered_at: Option<DateTime<Utc>>,
    pub reopened_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reopened_at: Option<DateTime<Utc>>,
    pub consecutive_within_target_trees: usize,
    pub recovery_threshold: usize,
    pub recent_window_limit: usize,
    pub recent_window_trees: usize,
    pub recent_advisory_overrun_trees: usize,
    pub recent_unexplained_advisory_trees: usize,
    pub recent_busy_host_advisory_trees: usize,
    pub lifetime_advisory_overrun_trees: usize,
    pub lifetime_unexplained_advisory_trees: usize,
    pub lifetime_busy_host_advisory_trees: usize,
    pub lifetime_advisory_landings: usize,
    pub lifetime_slow_executions: usize,
    pub lifetime_double_target_runs: usize,
    pub affected_changes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_run_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_excess_ms: Option<u64>,
    pub receipt_links: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_slow: Option<ObservationRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_slow: Option<ObservationRef>,
    pub join_gaps: GroupJoinGaps,
}

/// Where an execution observation originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionSource {
    Integration,
    Publication,
}

/// How a group's stable declaration digest was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeclarationSource {
    /// Explicit `declaration` digest recorded on the verification event.
    Declaration,
    /// `work_identity.declaration` recorded in command timing.
    WorkIdentity,
    /// SHA-256 digest of the command string when no declaration digest existed.
    CommandDigest,
}

/// At-run budget verdict recorded with a verification execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AtRunOutcome {
    OnTime,
    Excused,
    Suspended,
    AdvisoryOverrun,
    OverBudget,
    Unmeasured,
    Undeclared,
}

impl From<&BudgetVerdict> for AtRunOutcome {
    fn from(verdict: &BudgetVerdict) -> Self {
        match verdict {
            BudgetVerdict::WithinBudget => Self::OnTime,
            BudgetVerdict::Excused => Self::Excused,
            BudgetVerdict::Suspended => Self::Suspended,
            BudgetVerdict::AdvisoryOverrun => Self::AdvisoryOverrun,
            BudgetVerdict::OverBudget => Self::OverBudget,
            BudgetVerdict::Unmeasured => Self::Unmeasured,
            BudgetVerdict::Undeclared => Self::Undeclared,
        }
    }
}

/// Recorded budget judgement preserved on an execution observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtRunBudget {
    pub budget_ms: Option<u64>,
    pub outcome: AtRunOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_mode: Option<BudgetMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_acceptance_basis: Option<BudgetAcceptanceBasis>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<BudgetSource>,
}

impl AtRunBudget {
    fn from_judgement(judgement: &BudgetJudgement) -> Self {
        Self {
            budget_ms: judgement.budget_ms,
            outcome: AtRunOutcome::from(&judgement.verdict),
            budget_mode: judgement.budget_mode,
            budget_acceptance_basis: judgement.budget_acceptance_basis,
            sources: judgement.sources.clone(),
        }
    }
}

/// Host evidence preserved alongside a measured execution when available.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_average: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_user_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_system_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_busy_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_capacity_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excuse_other_cpu_basis_points: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspension_event_id: Option<String>,
}

impl HostEvidence {
    fn from_timing(hostname: Option<&str>, timing: &VerificationTiming) -> Option<Self> {
        let hostname = hostname.filter(|h| !h.is_empty()).map(str::to_owned);
        let excuse_other_cpu_basis_points = timing
            .budget_at_run
            .as_deref()
            .and_then(|b| b.excuse.as_deref())
            .map(|e| e.other_cpu_basis_points);
        let suspension_event_id = timing
            .budget_at_run
            .as_deref()
            .and_then(|b| b.suspension.as_deref())
            .map(|s| s.event_id.clone());
        let evidence = Self {
            hostname,
            load_average: timing.load_average,
            core_count: timing.core_count,
            cpu_user_ms: timing.cpu_user_ms,
            cpu_system_ms: timing.cpu_system_ms,
            host_busy_ms: timing.host_busy_ms,
            host_capacity_ms: timing.host_capacity_ms,
            instructions: timing.instructions,
            excuse_other_cpu_basis_points,
            suspension_event_id,
        };
        let has_any = evidence.hostname.is_some()
            || evidence.load_average.is_some()
            || evidence.core_count.is_some()
            || evidence.cpu_user_ms.is_some()
            || evidence.cpu_system_ms.is_some()
            || evidence.host_busy_ms.is_some()
            || evidence.host_capacity_ms.is_some()
            || evidence.instructions.is_some()
            || evidence.excuse_other_cpu_basis_points.is_some()
            || evidence.suspension_event_id.is_some();
        has_any.then_some(evidence)
    }
}

/// Verified link between a measured gate execution and an actual completed
/// integration or multi-member landing.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LandingLink {
    pub change_id: String,
    pub integration_event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing_attempt: Option<String>,
    pub target_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_tree: Option<String>,
    pub integrated_commit: String,
    pub integrated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_authorization: Option<GateBudgetAuthorization>,
}

/// One deduplicated measured gate execution reconstructed from ledger events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub origin: String,
    pub execution_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub receipt_event_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duplicate_receipt_event_ids: Vec<String>,
    pub recorded_at: DateTime<Utc>,
    pub source: ExecutionSource,
    pub gate: String,
    pub declaration_digest: String,
    pub declaration_source: DeclarationSource,
    pub command_digest: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    pub result: VerifyResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub attested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_at_run: Option<AtRunBudget>,
    /// Strictly `run_ms > budget_ms`; `None` when equal, within budget, or unmeasured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excess_ms: Option<u64>,
    pub policy_mode: PolicyMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_evidence: Option<HostEvidence>,
    pub affected_changes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub landed_links: Vec<LandingLink>,
}

impl Observation {
    /// Positive budget recorded at run time, if any.
    pub fn positive_budget_ms(&self) -> Option<u64> {
        self.budget_at_run
            .as_ref()
            .and_then(|b| b.budget_ms)
            .filter(|ms| *ms > 0)
    }

    /// The tree observed by the run (`tested_tree` preferred over commit `tree`).
    pub fn observed_tree(&self) -> Option<&str> {
        self.tested_tree.as_deref().or(self.tree.as_deref())
    }
}

/// Comparable gate group key. Excludes session, model, actor, commit revision,
/// and individual `run_id`s so recurring executions of the same comparable gate
/// share one history, while a changed target, declaration/command, budget, or
/// policy mode begins a distinct group.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GroupKey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    pub gate: String,
    pub declaration_digest: String,
    pub declaration_source: DeclarationSource,
    pub command_digest: String,
    pub budget_ms: u64,
    pub policy_mode: PolicyMode,
}

/// Slow qualifying passes partitioned by their at-run budget outcome.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlowBreakdown {
    pub excused: usize,
    pub suspended: usize,
    pub over_budget: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub advisory_overrun: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub other: usize,
}

/// Non-qualifying executions excluded from successful pass and landing counts.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedExecutions {
    pub failed: usize,
    pub timed_out: usize,
    pub attested: usize,
    pub not_admitted: usize,
    pub unmeasured: usize,
}

/// Speculative, abandoned, provisional, or interrupted landing attempts
/// excluded from landed counts.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedLandings {
    pub abandoned_attempts: usize,
    pub interrupted_attempts: usize,
    pub provisional_integrations: usize,
    pub ready_to_send: usize,
}

/// Detail for a verified integration link whose verification receipt is missing
/// from the ledger.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MissingReceiptGap {
    pub change_id: String,
    pub integration_event_id: String,
    pub gate: String,
    pub receipt_event_id: String,
}

/// Per-group unknowns and missing evidence fields.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupJoinGaps {
    pub missing_run_id_executions: usize,
    pub missing_tested_tree_executions: usize,
    pub missing_landed_tree_links: usize,
    pub missing_target_branch_executions: usize,
}

/// Ledger-wide explicit join gaps and unknowns surfaced during reconstruction.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinGaps {
    /// External integrations asserted after the fact (carry no receipt link).
    pub asserted_integrations: usize,
    /// Legacy `change-closed` events with `outcome = integrated` (no receipt link).
    pub legacy_closed_integrations: usize,
    /// Legacy `change-integrated` events recorded without an authorization basis.
    pub integrations_without_authorization: usize,
    /// `gate_evidence` receipt IDs on integrations whose receipt event is absent.
    pub missing_receipt_links: usize,
    /// `verification-reused` events whose referenced receipt event is absent.
    pub missing_reused_receipt_links: usize,
    /// Copied publication receipts (`work_copied`) whose original execution is absent.
    pub missing_copied_publication_origins: usize,
    /// Integration `gate_evidence` pointing to an excluded (non-pass/timed-out/attested) receipt.
    pub ineligible_receipt_links: usize,
    /// Legacy `verification-recorded` executions lacking `run_id` (keyed by `event_id`).
    pub missing_run_id_executions: usize,
    /// Qualifying executions lacking `tested_tree`.
    pub missing_tested_tree_executions: usize,
    /// Verified integration links whose landed tree could not be established.
    pub missing_landed_tree_links: usize,
    /// Budgeted executions whose destination target branch was absent from history.
    pub missing_target_branch_executions: usize,
    /// Changes that could not be read from the ledger.
    pub unreadable_changes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_receipt_details: Vec<MissingReceiptGap>,
}

impl JoinGaps {
    pub fn has_any(&self) -> bool {
        self.asserted_integrations > 0
            || self.legacy_closed_integrations > 0
            || self.integrations_without_authorization > 0
            || self.missing_receipt_links > 0
            || self.missing_reused_receipt_links > 0
            || self.missing_copied_publication_origins > 0
            || self.ineligible_receipt_links > 0
            || self.missing_run_id_executions > 0
            || self.missing_tested_tree_executions > 0
            || self.missing_landed_tree_links > 0
            || self.missing_target_branch_executions > 0
            || self.unreadable_changes > 0
    }
}

/// Compact summary of one representative slow execution (latest or peak) kept on
/// a group summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationRef {
    pub origin: String,
    pub execution_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub receipt_event_id: String,
    pub recorded_at: DateTime<Utc>,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_tree: Option<String>,
    pub run_ms: u64,
    pub budget_at_run: AtRunBudget,
    pub excess_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_evidence: Option<HostEvidence>,
    pub affected_changes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub landed_links: Vec<LandingLink>,
}

impl ObservationRef {
    fn from_slow(obs: &Observation) -> Option<Self> {
        Some(Self {
            origin: obs.origin.clone(),
            execution_id: obs.execution_id.clone(),
            run_id: obs.run_id.clone(),
            receipt_event_id: obs.receipt_event_id.clone(),
            recorded_at: obs.recorded_at,
            revision: obs.revision.clone(),
            tested_tree: obs.tested_tree.clone(),
            run_ms: obs.run_ms?,
            budget_at_run: obs.budget_at_run.clone()?,
            excess_ms: obs.excess_ms?,
            host_evidence: obs.host_evidence.clone(),
            affected_changes: obs.affected_changes.clone(),
            landed_links: obs.landed_links.clone(),
        })
    }
}

/// Aggregated observation and landing-evidence summary for one comparable gate
/// group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupSummary {
    pub key: GroupKey,
    pub command: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub replaced: bool,
    pub origins: Vec<String>,
    pub distinct_executions: usize,
    pub qualifying_passes: usize,
    pub on_time_passes: usize,
    pub slow_passes: usize,
    pub slow_by_outcome: SlowBreakdown,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub double_target_runs: usize,
    pub excluded: ExcludedExecutions,
    pub distinct_tested_trees: usize,
    pub distinct_slow_tested_trees: usize,
    pub distinct_landed_trees: usize,
    pub distinct_slow_landed_trees: usize,
    pub landed_executions: usize,
    pub slow_landed_executions: usize,
    pub affected_changes: Vec<String>,
    pub slow_affected_changes: Vec<String>,
    pub landed_changes: Vec<String>,
    pub slow_landed_changes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_run_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_excess_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_slow: Option<ObservationRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_slow: Option<ObservationRef>,
    pub join_gaps: GroupJoinGaps,
}

/// Ledger-wide aggregate summary across all observed gate executions.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub total_executions: usize,
    pub budgeted_executions: usize,
    pub unbudgeted_executions: usize,
    pub qualifying_passes: usize,
    pub on_time_passes: usize,
    pub slow_passes: usize,
    pub slow_by_outcome: SlowBreakdown,
    pub excluded: ExcludedExecutions,
    pub distinct_tested_trees: usize,
    pub distinct_slow_tested_trees: usize,
    pub distinct_landed_trees: usize,
    pub distinct_slow_landed_trees: usize,
    pub landed_executions: usize,
    pub slow_landed_executions: usize,
    pub affected_changes: usize,
    pub slow_affected_changes: usize,
    pub landed_changes: usize,
    pub slow_landed_changes: usize,
}

/// Read-only grouped overrun observation report embedded in `arc gates`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub summary: Summary,
    pub groups: Vec<GroupSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub performance_items: Vec<PerformanceItem>,
    pub excluded_landings: ExcludedLandings,
    pub join_gaps: JoinGaps,
}

/// Complete analysis output for programmatic callers: both the per-execution
/// observations and the grouped report.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    pub observations: Vec<Observation>,
    pub report: Report,
}

impl Report {
    /// Render a concise human-readable overrun observation section for `arc gates`.
    pub fn render(&self) {
        if self.groups.is_empty() && !self.join_gaps.has_any() {
            return;
        }
        let s = &self.summary;
        let adv_summary = if s.slow_by_outcome.advisory_overrun > 0 {
            format!(", {} advisory-overrun", s.slow_by_outcome.advisory_overrun)
        } else {
            String::new()
        };
        println!(
            "overruns: {} budgeted executions ({} qualifying passes, {} slow: {} excused, {} suspended, {} over-budget{adv_summary}; {} tested trees, {} landed trees; {} affected changes, {} landed)",
            s.budgeted_executions,
            s.qualifying_passes,
            s.slow_passes,
            s.slow_by_outcome.excused,
            s.slow_by_outcome.suspended,
            s.slow_by_outcome.over_budget,
            s.distinct_tested_trees,
            s.distinct_landed_trees,
            s.affected_changes,
            s.landed_changes,
        );
        for group in &self.groups {
            let target = group.key.target_branch.as_deref().unwrap_or("unknown");
            let decl = short_digest(&group.key.declaration_digest);
            let peak = group
                .peak_excess_ms
                .map_or_else(|| "-".into(), |ms| format!("+{}", format_ms(ms)));
            let adv_group = if group.slow_by_outcome.advisory_overrun > 0 {
                format!(
                    ", {} advisory-overrun",
                    group.slow_by_outcome.advisory_overrun
                )
            } else {
                String::new()
            };
            let replaced = if group.replaced { " [replaced]" } else { "" };
            println!(
                "  {target}/{} [{decl}]{replaced} budget {} ({}): {} passes ({} on-time, {} slow: {} excused, {} suspended, {} over-budget{adv_group}; peak {peak}); {} tested trees ({} slow), {} landed trees ({} slow); {} changes ({} landed)",
                group.key.gate,
                crate::gate_budget::duration(group.key.budget_ms),
                group.key.policy_mode.as_str(),
                group.qualifying_passes,
                group.on_time_passes,
                group.slow_passes,
                group.slow_by_outcome.excused,
                group.slow_by_outcome.suspended,
                group.slow_by_outcome.over_budget,
                group.distinct_tested_trees,
                group.distinct_slow_tested_trees,
                group.distinct_landed_trees,
                group.distinct_slow_landed_trees,
                group.affected_changes.len(),
                group.landed_changes.len(),
            );
        }
        if !self.performance_items.is_empty() {
            let active = self
                .performance_items
                .iter()
                .filter(|item| item.state == PerformanceItemState::Active)
                .count();
            let priority = self
                .performance_items
                .iter()
                .filter(|item| item.priority)
                .count();
            let recovered = self.performance_items.len() - active;
            println!(
                "performance items: {active} active ({priority} priority), {recovered} recovered"
            );
            for item in &self.performance_items {
                let target = item.key.target_branch.as_deref().unwrap_or("unknown");
                let decl = short_digest(&item.key.declaration_digest);
                let replaced = if item.replaced { " [replaced]" } else { "" };
                let priority_badge = if item.priority {
                    let reasons = item
                        .priority_reasons
                        .iter()
                        .map(|reason| reason.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(" [PRIORITY: {reasons}]")
                } else {
                    String::new()
                };
                let peak = item
                    .peak_excess_ms
                    .map_or_else(|| "-".into(), |ms| format!("+{}", format_ms(ms)));
                let reopen_note = if item.reopened_count > 0 {
                    format!("; reopened {}", item.reopened_count)
                } else {
                    String::new()
                };
                println!(
                    "  [{}]{priority_badge} {target}/{} [{decl}]{replaced} budget {} ({}): recent {}/{} unexplained ({} busy-host); lifetime {} advisory trees ({} landings, {} changes, {} receipts, peak {peak}); recovery streak {}/{}{reopen_note}",
                    item.state.as_str(),
                    item.key.gate,
                    crate::gate_budget::duration(item.key.budget_ms),
                    item.key.policy_mode.as_str(),
                    item.recent_unexplained_advisory_trees,
                    item.recent_window_trees,
                    item.recent_busy_host_advisory_trees,
                    item.lifetime_advisory_overrun_trees,
                    item.lifetime_advisory_landings,
                    item.affected_changes.len(),
                    item.receipt_links.len(),
                    item.consecutive_within_target_trees,
                    item.recovery_threshold,
                );
            }
        }
        if self.join_gaps.has_any() {
            let g = &self.join_gaps;
            let mut parts = Vec::new();
            if g.asserted_integrations > 0 {
                parts.push(format!("{} asserted", g.asserted_integrations));
            }
            if g.legacy_closed_integrations > 0 {
                parts.push(format!("{} legacy-closed", g.legacy_closed_integrations));
            }
            if g.integrations_without_authorization > 0 {
                parts.push(format!(
                    "{} without-authorization",
                    g.integrations_without_authorization
                ));
            }
            if g.missing_receipt_links > 0 {
                parts.push(format!("{} missing-receipt", g.missing_receipt_links));
            }
            if g.missing_reused_receipt_links > 0 {
                parts.push(format!(
                    "{} missing-reused-receipt",
                    g.missing_reused_receipt_links
                ));
            }
            if g.missing_copied_publication_origins > 0 {
                parts.push(format!(
                    "{} missing-publication-origin",
                    g.missing_copied_publication_origins
                ));
            }
            if g.ineligible_receipt_links > 0 {
                parts.push(format!("{} ineligible-receipt", g.ineligible_receipt_links));
            }
            if g.missing_run_id_executions > 0 {
                parts.push(format!("{} missing-run-id", g.missing_run_id_executions));
            }
            if g.missing_tested_tree_executions > 0 {
                parts.push(format!(
                    "{} missing-tested-tree",
                    g.missing_tested_tree_executions
                ));
            }
            if g.missing_landed_tree_links > 0 {
                parts.push(format!(
                    "{} missing-landed-tree",
                    g.missing_landed_tree_links
                ));
            }
            if g.missing_target_branch_executions > 0 {
                parts.push(format!(
                    "{} missing-target-branch",
                    g.missing_target_branch_executions
                ));
            }
            if g.unreadable_changes > 0 {
                parts.push(format!("{} unreadable-changes", g.unreadable_changes));
            }
            println!("  join gaps: {}", parts.join(", "));
        }
    }
}

/// Immutable deduplication key for one real gate execution.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ExecutionIdentity {
    /// Standard verification run keyed by `(origin, gate, run_id)`.
    RunId {
        origin: String,
        gate: String,
        run_id: String,
    },
    /// Legacy verification record lacking `run_id`, keyed by `(origin, gate, event_id)`.
    LegacyEvent {
        origin: String,
        gate: String,
        event_id: String,
    },
    /// Genuine (non-copied) publication gate execution, keyed by `(origin, gate, event_id)`.
    PublicationEvent {
        origin: String,
        gate: String,
        event_id: String,
    },
}

impl ExecutionIdentity {
    fn execution_id(&self) -> &str {
        match self {
            Self::RunId { run_id, .. } => run_id,
            Self::LegacyEvent { event_id, .. } | Self::PublicationEvent { event_id, .. } => {
                event_id
            }
        }
    }
}

#[derive(Debug, Clone)]
struct RawExecution {
    origin: String,
    run_id: Option<String>,
    canonical_event_id: String,
    recorded_at: DateTime<Utc>,
    source: ExecutionSource,
    gate: String,
    declaration_digest: String,
    declaration_source: DeclarationSource,
    command_digest: String,
    command: String,
    explicit_target: Option<String>,
    primary_change_id: Option<String>,
    revision: String,
    tested_tree: Option<String>,
    tree: Option<String>,
    result: VerifyResult,
    exit_code: Option<i32>,
    timed_out: bool,
    attested: bool,
    run_ms: Option<u64>,
    budget_at_run: Option<AtRunBudget>,
    excess_ms: Option<u64>,
    host_evidence: Option<HostEvidence>,
    all_receipt_event_ids: BTreeSet<String>,
    affected_changes: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct RawReuse {
    change_id: String,
    evidence_event_id: String,
}

#[derive(Debug, Clone)]
struct RawStandaloneIntegration {
    change_id: String,
    event_id: String,
    target_branch: String,
    integrated_commit: String,
    integrated_at: DateTime<Utc>,
    gate_evidence: Option<BTreeMap<String, String>>,
    gate_budget_authorizations: BTreeMap<String, GateBudgetAuthorization>,
    landing: Option<LandingMembership>,
}

#[derive(Debug, Clone)]
struct RawLandingCompleted {
    event_id: String,
    attempt: String,
    target_branch: String,
    tree: String,
    integrated_at: DateTime<Utc>,
    gate_evidence: BTreeMap<String, String>,
    members: Vec<RawLandedMember>,
}

#[derive(Debug, Clone)]
struct RawLandedMember {
    change_id: String,
    integrated_commit: String,
    gate_evidence: BTreeMap<String, String>,
    gate_budget_authorizations: BTreeMap<String, GateBudgetAuthorization>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PublicationSignature {
    origin: String,
    target: String,
    tree: String,
    gate: String,
    declaration_digest: String,
    command_digest: String,
}

#[derive(Debug, Clone)]
struct CopiedPublicationReceipt {
    signature: PublicationSignature,
    event_id: String,
    created_at: DateTime<Utc>,
}

/// Single-pass streaming collector that reconstructs deduplicated gate
/// execution observations, comparable gate groups, verified landing links,
/// and explicit join gaps regardless of event or import replay order.
#[derive(Default)]
pub struct Collector {
    cutoff: Option<DateTime<Utc>>,
    unreadable_changes: usize,
    executions: BTreeMap<ExecutionIdentity, RawExecution>,
    receipt_to_execution: BTreeMap<String, ExecutionIdentity>,
    run_events: BTreeMap<(String, String), GateEvent>,
    reuses: BTreeMap<(String, String), RawReuse>,
    change_opened: BTreeMap<String, (DateTime<Utc>, String, String)>,
    branch_to_change: BTreeMap<String, (DateTime<Utc>, String)>,
    integrated_target: BTreeMap<String, (DateTime<Utc>, String)>,
    standalone_integrations: BTreeMap<(String, String), RawStandaloneIntegration>,
    completed_landings: BTreeMap<(String, String), RawLandingCompleted>,
    completed_landing_event_ids: BTreeSet<String>,
    prepared_attempts: BTreeSet<String>,
    completed_attempts: BTreeSet<String>,
    abandoned_attempts: BTreeSet<String>,
    asserted_integrations: BTreeSet<(String, String)>,
    legacy_closed_integrations: BTreeSet<(String, String)>,
    provisional_integrations: BTreeSet<(String, String)>,
    ready_to_send: BTreeSet<(String, String)>,
    publication_originals: BTreeMap<PublicationSignature, Vec<(DateTime<Utc>, ExecutionIdentity)>>,
    copied_publications: BTreeMap<(String, String), CopiedPublicationReceipt>,
}

impl Collector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ignore events whose `created_at` is strictly after `cutoff`.
    #[cfg(test)]
    pub fn with_cutoff(cutoff: DateTime<Utc>) -> Self {
        Self {
            cutoff: Some(cutoff),
            ..Self::default()
        }
    }

    pub fn record_unreadable_change(&mut self) {
        self.unreadable_changes += 1;
    }

    /// Collect all repository and per-change events from an existing
    /// `LedgerRead` in a single pass without reducing any change states.
    #[cfg(test)]
    pub fn collect_read(read: &LedgerRead<'_>, cutoff: Option<DateTime<Utc>>) -> Result<Analysis> {
        let mut collector = match cutoff {
            Some(ts) => Self::with_cutoff(ts),
            None => Self::new(),
        };
        for event in read.repository_events()? {
            collector.observe_event(event);
        }
        for id in read.change_ids()? {
            match read.held_events(&id) {
                Ok(events) => {
                    for event in events.iter() {
                        collector.observe_event(event);
                    }
                }
                Err(_) => collector.record_unreadable_change(),
            }
        }
        Ok(collector.finish())
    }

    /// Observe one event from either repository events or a change's event log.
    /// May be called in any order; duplicate replays are idempotent.
    pub fn observe_event(&mut self, event: &Event) {
        if let Some(cutoff) = self.cutoff {
            if event.created_at > cutoff {
                return;
            }
        }
        let dedup_event_key = (event.repository_id.clone(), event.event_id.clone());
        match &event.payload {
            Payload::ChangeOpened {
                branch,
                target_branch,
                ..
            } => {
                let entry = self
                    .change_opened
                    .entry(event.change_id.clone())
                    .or_insert_with(|| (event.created_at, branch.clone(), target_branch.clone()));
                if event.created_at >= entry.0 {
                    *entry = (event.created_at, branch.clone(), target_branch.clone());
                }
                let branch_entry = self
                    .branch_to_change
                    .entry(branch.clone())
                    .or_insert_with(|| (event.created_at, event.change_id.clone()));
                if event.created_at >= branch_entry.0 {
                    *branch_entry = (event.created_at, event.change_id.clone());
                }
            }
            Payload::VerificationRunStarted {
                event: gate_event, ..
            } => {
                self.run_events.insert(
                    (event.repository_id.clone(), event.event_id.clone()),
                    *gate_event,
                );
            }
            Payload::VerificationRecorded {
                declaration,
                gate,
                command,
                revision,
                result,
                exit_code,
                timing,
                timed_out,
                hostname,
                attested,
                run_id,
                tested_tree,
                tree,
                ..
            } => {
                let Some(gate_name) = gate.as_deref() else {
                    // Ad-hoc `--cmd` or acceptance probes are not named gates.
                    return;
                };
                let identity = match run_id.as_deref().filter(|id| !id.is_empty()) {
                    Some(run_id) => ExecutionIdentity::RunId {
                        origin: event.repository_id.clone(),
                        gate: gate_name.to_string(),
                        run_id: run_id.to_string(),
                    },
                    None => ExecutionIdentity::LegacyEvent {
                        origin: event.repository_id.clone(),
                        gate: gate_name.to_string(),
                        event_id: event.event_id.clone(),
                    },
                };
                let command_digest = sha256_digest(command.as_bytes());
                let (declaration_digest, declaration_source) =
                    resolve_declaration_digest(declaration.as_deref(), timing, &command_digest);
                let budget_at_run = timing
                    .budget_at_run
                    .as_deref()
                    .map(AtRunBudget::from_judgement);
                let excess_ms = compute_strict_excess(
                    timing.run_ms,
                    budget_at_run.as_ref().and_then(|b| b.budget_ms),
                );
                let host_evidence = HostEvidence::from_timing(Some(hostname.as_str()), timing);
                let raw = RawExecution {
                    origin: event.repository_id.clone(),
                    run_id: run_id.clone().filter(|id| !id.is_empty()),
                    canonical_event_id: event.event_id.clone(),
                    recorded_at: event.created_at,
                    source: ExecutionSource::Integration,
                    gate: gate_name.to_string(),
                    declaration_digest,
                    declaration_source,
                    command_digest,
                    command: command.clone(),
                    explicit_target: None,
                    primary_change_id: Some(event.change_id.clone()),
                    revision: revision.clone(),
                    tested_tree: tested_tree.clone(),
                    tree: tree.clone(),
                    result: *result,
                    exit_code: *exit_code,
                    timed_out: *timed_out,
                    attested: *attested,
                    run_ms: timing.run_ms,
                    budget_at_run,
                    excess_ms,
                    host_evidence,
                    all_receipt_event_ids: BTreeSet::from([event.event_id.clone()]),
                    affected_changes: BTreeSet::from([event.change_id.clone()]),
                };
                self.receipt_to_execution
                    .insert(event.event_id.clone(), identity.clone());
                self.insert_or_merge_execution(identity, raw);
            }
            Payload::VerificationReused {
                evidence_event_id, ..
            } => {
                self.reuses.insert(
                    dedup_event_key,
                    RawReuse {
                        change_id: event.change_id.clone(),
                        evidence_event_id: evidence_event_id.clone(),
                    },
                );
            }
            Payload::PublicationVerified {
                target,
                revision,
                tree,
                gates,
                ..
            } => {
                for (gate_name, receipt) in gates {
                    let command_digest = sha256_digest(receipt.command.as_bytes());
                    let (declaration_digest, declaration_source) =
                        resolve_declaration_digest(None, &receipt.timing, &command_digest);
                    let signature = PublicationSignature {
                        origin: event.repository_id.clone(),
                        target: target.clone(),
                        tree: tree.clone(),
                        gate: gate_name.clone(),
                        declaration_digest: declaration_digest.clone(),
                        command_digest: command_digest.clone(),
                    };
                    if receipt.timing.work_copied {
                        self.copied_publications.insert(
                            (event.event_id.clone(), gate_name.clone()),
                            CopiedPublicationReceipt {
                                signature,
                                event_id: event.event_id.clone(),
                                created_at: event.created_at,
                            },
                        );
                        continue;
                    }
                    let identity = ExecutionIdentity::PublicationEvent {
                        origin: event.repository_id.clone(),
                        gate: gate_name.clone(),
                        event_id: event.event_id.clone(),
                    };
                    let budget_at_run = receipt
                        .timing
                        .budget_at_run
                        .as_deref()
                        .map(AtRunBudget::from_judgement);
                    let excess_ms = compute_strict_excess(
                        receipt.timing.run_ms,
                        budget_at_run.as_ref().and_then(|b| b.budget_ms),
                    );
                    let host_evidence =
                        HostEvidence::from_timing(receipt.hostname.as_deref(), &receipt.timing);
                    let raw = RawExecution {
                        origin: event.repository_id.clone(),
                        run_id: None,
                        canonical_event_id: event.event_id.clone(),
                        recorded_at: event.created_at,
                        source: ExecutionSource::Publication,
                        gate: gate_name.clone(),
                        declaration_digest,
                        declaration_source,
                        command_digest,
                        command: receipt.command.clone(),
                        explicit_target: Some(target.clone()),
                        primary_change_id: None,
                        revision: revision.clone(),
                        tested_tree: Some(tree.clone()),
                        tree: Some(tree.clone()),
                        result: receipt.result,
                        exit_code: None,
                        timed_out: false,
                        attested: false,
                        run_ms: receipt.timing.run_ms,
                        budget_at_run,
                        excess_ms,
                        host_evidence,
                        all_receipt_event_ids: BTreeSet::from([event.event_id.clone()]),
                        affected_changes: BTreeSet::new(),
                    };
                    self.insert_or_merge_execution(identity.clone(), raw);
                    self.publication_originals
                        .entry(signature)
                        .or_default()
                        .push((event.created_at, identity));
                }
            }
            Payload::ChangeIntegrated {
                integrated_commit,
                target_branch,
                authorization,
                landing,
                ..
            } => {
                self.record_integrated_target(&event.change_id, event.created_at, target_branch);
                self.standalone_integrations.insert(
                    dedup_event_key,
                    RawStandaloneIntegration {
                        change_id: event.change_id.clone(),
                        event_id: event.event_id.clone(),
                        target_branch: target_branch.clone(),
                        integrated_commit: integrated_commit.clone(),
                        integrated_at: event.created_at,
                        gate_evidence: authorization.as_ref().map(|a| a.gate_evidence.clone()),
                        gate_budget_authorizations: authorization
                            .as_ref()
                            .map(|a| a.gate_budget_authorizations.clone())
                            .unwrap_or_default(),
                        landing: landing.clone(),
                    },
                );
            }
            Payload::LandingPrepared { attempt, .. } => {
                self.prepared_attempts.insert(attempt.clone());
            }
            Payload::LandingAbandoned { attempt, .. } => {
                self.abandoned_attempts.insert(attempt.clone());
            }
            Payload::LandingCompleted {
                attempt,
                target_branch,
                tree,
                gate_evidence,
                members,
                ..
            } => {
                self.completed_attempts.insert(attempt.clone());
                self.completed_landing_event_ids
                    .insert(event.event_id.clone());
                let raw_members = members
                    .iter()
                    .map(|member| {
                        self.record_integrated_target(
                            &member.change_id,
                            event.created_at,
                            target_branch,
                        );
                        RawLandedMember {
                            change_id: member.change_id.clone(),
                            integrated_commit: member.integrated_commit.clone(),
                            gate_evidence: member.authorization.gate_evidence.clone(),
                            gate_budget_authorizations: member
                                .authorization
                                .gate_budget_authorizations
                                .clone(),
                        }
                    })
                    .collect();
                self.completed_landings.insert(
                    dedup_event_key,
                    RawLandingCompleted {
                        event_id: event.event_id.clone(),
                        attempt: attempt.clone(),
                        target_branch: target_branch.clone(),
                        tree: tree.clone(),
                        integrated_at: event.created_at,
                        gate_evidence: gate_evidence.clone(),
                        members: raw_members,
                    },
                );
            }
            Payload::IntegrationAsserted { target_branch, .. } => {
                self.record_integrated_target(&event.change_id, event.created_at, target_branch);
                self.asserted_integrations.insert(dedup_event_key);
            }
            Payload::ChangeClosed {
                outcome: Closure::Integrated,
                ..
            } => {
                self.legacy_closed_integrations.insert(dedup_event_key);
            }
            Payload::ChangeProvisionallyIntegrated { .. } => {
                self.provisional_integrations.insert(dedup_event_key);
            }
            Payload::ReadyToSend { .. } => {
                self.ready_to_send.insert(dedup_event_key);
            }
            _ => {}
        }
    }

    fn record_integrated_target(
        &mut self,
        change_id: &str,
        at: DateTime<Utc>,
        target_branch: &str,
    ) {
        let entry = self
            .integrated_target
            .entry(change_id.to_string())
            .or_insert_with(|| (at, target_branch.to_string()));
        if at >= entry.0 {
            *entry = (at, target_branch.to_string());
        }
    }

    fn insert_or_merge_execution(&mut self, identity: ExecutionIdentity, candidate: RawExecution) {
        match self.executions.get_mut(&identity) {
            None => {
                self.executions.insert(identity, candidate);
            }
            Some(existing) => {
                existing
                    .all_receipt_event_ids
                    .extend(candidate.all_receipt_event_ids.iter().cloned());
                existing
                    .affected_changes
                    .extend(candidate.affected_changes.iter().cloned());
                // Deterministic canonical selection independent of replay/import order.
                if (candidate.recorded_at, candidate.canonical_event_id.as_str())
                    < (existing.recorded_at, existing.canonical_event_id.as_str())
                {
                    let all_ids = std::mem::take(&mut existing.all_receipt_event_ids);
                    let changes = std::mem::take(&mut existing.affected_changes);
                    *existing = candidate;
                    existing.all_receipt_event_ids = all_ids;
                    existing.affected_changes = changes;
                }
            }
        }
    }

    /// Resolve a change's destination target branch from recorded facts:
    /// accepted integration target first, then transitively following stacked
    /// `ChangeOpened` branch chains with cycle protection.
    fn resolve_change_target(&self, change_id: &str) -> Option<String> {
        if let Some((_, target)) = self.integrated_target.get(change_id) {
            return Some(target.clone());
        }
        let mut current = change_id;
        let mut visited = BTreeSet::new();
        loop {
            if !visited.insert(current.to_string()) {
                return None;
            }
            let (_, _, target_branch) = self.change_opened.get(current)?;
            if let Some((_, parent_change)) = self.branch_to_change.get(target_branch) {
                if let Some((_, parent_target)) = self.integrated_target.get(parent_change) {
                    return Some(parent_target.clone());
                }
                current = parent_change.as_str();
                continue;
            }
            return Some(target_branch.clone());
        }
    }

    /// Finalize all cross-references, deduplications, landing joins, and group
    /// aggregations into a deterministic `Analysis`.
    #[cfg(test)]
    pub fn finish(self) -> Analysis {
        self.finish_with_current(&BTreeMap::new())
    }

    /// Finalize all cross-references, deduplications, landing joins, group
    /// aggregations, and D4–D6 performance item lifecycles, labelling replaced
    /// historical groups against `current_declarations` when supplied.
    pub fn finish_with_current(
        mut self,
        current_declarations: &BTreeMap<String, CurrentDeclaration>,
    ) -> Analysis {
        let mut join_gaps = JoinGaps {
            asserted_integrations: self.asserted_integrations.len(),
            legacy_closed_integrations: self.legacy_closed_integrations.len(),
            unreadable_changes: self.unreadable_changes,
            ..JoinGaps::default()
        };

        // 1. Apply VerificationRunStarted event kind (integration vs publication).
        for raw in self.executions.values_mut() {
            if let Some(run_id) = raw.run_id.as_deref() {
                if let Some(GateEvent::Publication) = self
                    .run_events
                    .get(&(raw.origin.clone(), run_id.to_string()))
                {
                    raw.source = ExecutionSource::Publication;
                }
            }
        }

        // 2. Deduplicate copied publication receipts against original executions.
        for originals in self.publication_originals.values_mut() {
            originals.sort();
            originals.dedup();
        }
        for copied in self.copied_publications.values() {
            let matched = self
                .publication_originals
                .get(&copied.signature)
                .and_then(|list| {
                    list.iter()
                        .rev()
                        .find(|(at, _)| *at <= copied.created_at)
                        .or_else(|| list.first())
                })
                .map(|(_, id)| id.clone());
            match matched {
                Some(id) => {
                    if let Some(exec) = self.executions.get_mut(&id) {
                        exec.all_receipt_event_ids.insert(copied.event_id.clone());
                    }
                }
                None => {
                    join_gaps.missing_copied_publication_origins += 1;
                }
            }
        }

        // 3. Attach VerificationReused affected changes without creating new executions.
        for reuse in self.reuses.values() {
            if let Some(exec_id) = self.receipt_to_execution.get(&reuse.evidence_event_id) {
                if let Some(exec) = self.executions.get_mut(exec_id) {
                    exec.affected_changes.insert(reuse.change_id.clone());
                }
            } else {
                join_gaps.missing_reused_receipt_links += 1;
            }
        }

        // 4. Reconstruct verified landing links from LandingCompleted and standalone ChangeIntegrated.
        let mut landed_links_by_exec: BTreeMap<ExecutionIdentity, BTreeSet<LandingLink>> =
            BTreeMap::new();
        let mut missing_receipt_details: BTreeSet<MissingReceiptGap> = BTreeSet::new();
        let mut exec_verified_target: BTreeMap<ExecutionIdentity, String> = BTreeMap::new();

        // 4a. Multi-member (and single-member) completed landings.
        for completed in self.completed_landings.values() {
            let mut linked_member_gates: BTreeSet<(String, String)> = BTreeSet::new();
            for member in &completed.members {
                for (gate, receipt_event_id) in &member.gate_evidence {
                    linked_member_gates.insert((gate.clone(), receipt_event_id.clone()));
                    if let Some(exec_id) = self.receipt_to_execution.get(receipt_event_id).cloned()
                    {
                        if let Some(exec) = self.executions.get_mut(&exec_id) {
                            if is_eligible_for_landing_link(exec) {
                                exec.affected_changes.insert(member.change_id.clone());
                                exec_verified_target
                                    .entry(exec_id.clone())
                                    .or_insert_with(|| completed.target_branch.clone());
                                landed_links_by_exec.entry(exec_id).or_default().insert(
                                    LandingLink {
                                        change_id: member.change_id.clone(),
                                        integration_event_id: completed.event_id.clone(),
                                        landing_attempt: Some(completed.attempt.clone()),
                                        target_branch: completed.target_branch.clone(),
                                        landed_tree: Some(completed.tree.clone()),
                                        integrated_commit: member.integrated_commit.clone(),
                                        integrated_at: completed.integrated_at,
                                        budget_authorization: member
                                            .gate_budget_authorizations
                                            .get(gate)
                                            .cloned(),
                                    },
                                );
                            } else {
                                join_gaps.ineligible_receipt_links += 1;
                            }
                        }
                    } else {
                        missing_receipt_details.insert(MissingReceiptGap {
                            change_id: member.change_id.clone(),
                            integration_event_id: completed.event_id.clone(),
                            gate: gate.clone(),
                            receipt_event_id: receipt_event_id.clone(),
                        });
                    }
                }
            }
            // Check any top-level gate_evidence not already covered by a member.
            for (gate, receipt_event_id) in &completed.gate_evidence {
                if linked_member_gates.contains(&(gate.clone(), receipt_event_id.clone())) {
                    continue;
                }
                if !self.receipt_to_execution.contains_key(receipt_event_id) {
                    missing_receipt_details.insert(MissingReceiptGap {
                        change_id: "repository".to_string(),
                        integration_event_id: completed.event_id.clone(),
                        gate: gate.clone(),
                        receipt_event_id: receipt_event_id.clone(),
                    });
                }
            }
        }

        // 4b. Standalone ChangeIntegrated events (and derived ones only if their
        // LandingCompleted was not observed in repository events).
        for integrated in self.standalone_integrations.values() {
            if let Some(membership) = &integrated.landing {
                if self
                    .completed_landing_event_ids
                    .contains(&membership.completion_event_id)
                {
                    continue;
                }
            }
            let Some(gate_evidence) = &integrated.gate_evidence else {
                join_gaps.integrations_without_authorization += 1;
                continue;
            };
            for (gate, receipt_event_id) in gate_evidence {
                if let Some(exec_id) = self.receipt_to_execution.get(receipt_event_id).cloned() {
                    if let Some(exec) = self.executions.get_mut(&exec_id) {
                        if is_eligible_for_landing_link(exec) {
                            exec.affected_changes.insert(integrated.change_id.clone());
                            let landed_tree =
                                exec.tested_tree.clone().or_else(|| exec.tree.clone());
                            exec_verified_target
                                .entry(exec_id.clone())
                                .or_insert_with(|| integrated.target_branch.clone());
                            landed_links_by_exec
                                .entry(exec_id)
                                .or_default()
                                .insert(LandingLink {
                                    change_id: integrated.change_id.clone(),
                                    integration_event_id: integrated.event_id.clone(),
                                    landing_attempt: integrated
                                        .landing
                                        .as_ref()
                                        .map(|l| l.attempt.clone()),
                                    target_branch: integrated.target_branch.clone(),
                                    landed_tree,
                                    integrated_commit: integrated.integrated_commit.clone(),
                                    integrated_at: integrated.integrated_at,
                                    budget_authorization: integrated
                                        .gate_budget_authorizations
                                        .get(gate)
                                        .cloned(),
                                });
                        } else {
                            join_gaps.ineligible_receipt_links += 1;
                        }
                    }
                } else {
                    missing_receipt_details.insert(MissingReceiptGap {
                        change_id: integrated.change_id.clone(),
                        integration_event_id: integrated.event_id.clone(),
                        gate: gate.clone(),
                        receipt_event_id: receipt_event_id.clone(),
                    });
                }
            }
        }

        join_gaps.missing_receipt_links = missing_receipt_details.len();
        join_gaps.missing_receipt_details = missing_receipt_details.into_iter().collect();

        // 5. Excluded speculative/failed/interrupted landing attempts.
        let mut abandoned_attempts = 0usize;
        let mut interrupted_attempts = 0usize;
        for attempt in &self.prepared_attempts {
            if self.completed_attempts.contains(attempt) {
                continue;
            }
            if self.abandoned_attempts.contains(attempt) {
                abandoned_attempts += 1;
            } else {
                interrupted_attempts += 1;
            }
        }
        // Include abandoned attempts whose LandingPrepared was missing.
        for attempt in &self.abandoned_attempts {
            if !self.prepared_attempts.contains(attempt)
                && !self.completed_attempts.contains(attempt)
            {
                abandoned_attempts += 1;
            }
        }
        let excluded_landings = ExcludedLandings {
            abandoned_attempts,
            interrupted_attempts,
            provisional_integrations: self.provisional_integrations.len(),
            ready_to_send: self.ready_to_send.len(),
        };

        // 6. Materialize deterministic Observation records.
        let mut observations = Vec::with_capacity(self.executions.len());
        for (identity, raw) in &self.executions {
            let target_branch = exec_verified_target
                .get(identity)
                .cloned()
                .or_else(|| raw.explicit_target.clone())
                .or_else(|| {
                    raw.primary_change_id
                        .as_deref()
                        .and_then(|cid| self.resolve_change_target(cid))
                })
                .or_else(|| {
                    raw.affected_changes
                        .iter()
                        .find_map(|cid| self.resolve_change_target(cid))
                });
            let duplicate_receipt_event_ids = raw
                .all_receipt_event_ids
                .iter()
                .filter(|id| *id != &raw.canonical_event_id)
                .cloned()
                .collect();
            let landed_links: Vec<LandingLink> = landed_links_by_exec
                .remove(identity)
                .map(|set| set.into_iter().collect())
                .unwrap_or_default();
            let policy_mode = landed_links
                .iter()
                .find_map(|link| {
                    link.budget_authorization
                        .as_ref()
                        .map(|auth| PolicyMode::from(auth.effective_mode))
                })
                .or_else(|| {
                    raw.budget_at_run
                        .as_ref()
                        .and_then(|b| b.budget_mode)
                        .map(PolicyMode::from)
                })
                .unwrap_or(PolicyMode::LegacyStrict);
            observations.push(Observation {
                origin: raw.origin.clone(),
                execution_id: identity.execution_id().to_string(),
                run_id: raw.run_id.clone(),
                receipt_event_id: raw.canonical_event_id.clone(),
                duplicate_receipt_event_ids,
                recorded_at: raw.recorded_at,
                source: raw.source,
                gate: raw.gate.clone(),
                declaration_digest: raw.declaration_digest.clone(),
                declaration_source: raw.declaration_source,
                command_digest: raw.command_digest.clone(),
                command: raw.command.clone(),
                target_branch,
                revision: raw.revision.clone(),
                tested_tree: raw.tested_tree.clone(),
                tree: raw.tree.clone(),
                result: raw.result,
                exit_code: raw.exit_code,
                timed_out: raw.timed_out,
                attested: raw.attested,
                run_ms: raw.run_ms,
                budget_at_run: raw.budget_at_run.clone(),
                excess_ms: raw.excess_ms,
                policy_mode,
                host_evidence: raw.host_evidence.clone(),
                affected_changes: raw.affected_changes.iter().cloned().collect(),
                landed_links,
            });
        }
        observations.sort_by(|a, b| {
            (a.recorded_at, a.receipt_event_id.as_str(), a.gate.as_str()).cmp(&(
                b.recorded_at,
                b.receipt_event_id.as_str(),
                b.gate.as_str(),
            ))
        });

        // 7. Build comparable gate groups and ledger-wide summary in a single pass.
        let mut summary = Summary::default();
        let mut all_tested_trees: BTreeSet<String> = BTreeSet::new();
        let mut all_slow_tested_trees: BTreeSet<String> = BTreeSet::new();
        let mut all_landed_trees: BTreeSet<String> = BTreeSet::new();
        let mut all_slow_landed_trees: BTreeSet<String> = BTreeSet::new();
        let mut all_affected_changes: BTreeSet<String> = BTreeSet::new();
        let mut all_slow_affected_changes: BTreeSet<String> = BTreeSet::new();
        let mut all_landed_changes: BTreeSet<String> = BTreeSet::new();
        let mut all_slow_landed_changes: BTreeSet<String> = BTreeSet::new();

        let mut group_builders: BTreeMap<GroupKey, GroupBuilder> = BTreeMap::new();

        for obs in &observations {
            summary.total_executions += 1;
            if obs.source == ExecutionSource::Integration && obs.run_id.is_none() {
                join_gaps.missing_run_id_executions += 1;
            }
            let landing_budget_ms = obs.landed_links.iter().find_map(|link| {
                link.budget_authorization
                    .as_ref()
                    .and_then(|auth| auth.effective_budget_ms)
                    .filter(|ms| *ms > 0)
            });
            let Some(budget_ms) = landing_budget_ms.or_else(|| obs.positive_budget_ms()) else {
                summary.unbudgeted_executions += 1;
                continue;
            };
            summary.budgeted_executions += 1;
            if obs.target_branch.is_none() {
                join_gaps.missing_target_branch_executions += 1;
            }

            let key = GroupKey {
                target_branch: obs.target_branch.clone(),
                gate: obs.gate.clone(),
                declaration_digest: obs.declaration_digest.clone(),
                declaration_source: obs.declaration_source,
                command_digest: obs.command_digest.clone(),
                budget_ms,
                policy_mode: obs.policy_mode,
            };
            let builder = group_builders
                .entry(key)
                .or_insert_with(|| GroupBuilder::new(obs.command.clone()));
            builder.distinct_executions += 1;
            builder.origins.insert(obs.origin.clone());
            if obs.source == ExecutionSource::Integration && obs.run_id.is_none() {
                builder.join_gaps.missing_run_id_executions += 1;
            }
            if obs.target_branch.is_none() {
                builder.join_gaps.missing_target_branch_executions += 1;
            }
            builder.first_seen = Some(match builder.first_seen {
                Some(first) => first.min(obs.recorded_at),
                None => obs.recorded_at,
            });
            builder.last_seen = Some(match builder.last_seen {
                Some(last) => last.max(obs.recorded_at),
                None => obs.recorded_at,
            });

            if let Some(reason) = exclusion_reason(obs) {
                record_exclusion(&mut summary.excluded, reason);
                record_exclusion(&mut builder.excluded, reason);
                continue;
            }

            // Qualifying measured budgeted pass!
            summary.qualifying_passes += 1;
            builder.qualifying_passes += 1;
            let run_ms = obs.run_ms.expect("qualifying pass has run_ms");
            builder.worst_run_ms = Some(builder.worst_run_ms.map_or(run_ms, |w| w.max(run_ms)));

            if let Some(tree) = obs.observed_tree() {
                all_tested_trees.insert(tree.to_string());
                builder.tested_trees.insert(tree.to_string());
            } else {
                join_gaps.missing_tested_tree_executions += 1;
                builder.join_gaps.missing_tested_tree_executions += 1;
            }
            for change in &obs.affected_changes {
                all_affected_changes.insert(change.clone());
                builder.affected_changes.insert(change.clone());
            }

            let is_slow = obs.excess_ms.is_some();
            if u128::from(run_ms) >= u128::from(budget_ms) * 2 {
                builder.double_target_runs += 1;
            }
            if let Some(excess_ms) = obs.excess_ms {
                summary.slow_passes += 1;
                builder.slow_passes += 1;
                let outcome = obs
                    .budget_at_run
                    .as_ref()
                    .map(|b| b.outcome)
                    .unwrap_or(AtRunOutcome::OverBudget);
                record_slow_outcome(&mut summary.slow_by_outcome, outcome);
                record_slow_outcome(&mut builder.slow_by_outcome, outcome);
                builder.peak_excess_ms = Some(
                    builder
                        .peak_excess_ms
                        .map_or(excess_ms, |p| p.max(excess_ms)),
                );
                if let Some(tree) = obs.observed_tree() {
                    all_slow_tested_trees.insert(tree.to_string());
                    builder.slow_tested_trees.insert(tree.to_string());
                }
                for change in &obs.affected_changes {
                    all_slow_affected_changes.insert(change.clone());
                    builder.slow_affected_changes.insert(change.clone());
                }
                if let Some(obs_ref) = ObservationRef::from_slow(obs) {
                    if builder.last_slow.as_ref().is_none_or(|prev| {
                        (obs_ref.recorded_at, obs_ref.receipt_event_id.as_str())
                            > (prev.recorded_at, prev.receipt_event_id.as_str())
                    }) {
                        builder.last_slow = Some(obs_ref.clone());
                    }
                    if builder.peak_slow.as_ref().is_none_or(|prev| {
                        (
                            obs_ref.excess_ms,
                            obs_ref.recorded_at,
                            obs_ref.receipt_event_id.as_str(),
                        ) > (
                            prev.excess_ms,
                            prev.recorded_at,
                            prev.receipt_event_id.as_str(),
                        )
                    }) {
                        builder.peak_slow = Some(obs_ref);
                    }
                }
            } else {
                summary.on_time_passes += 1;
                builder.on_time_passes += 1;
            }

            if !obs.landed_links.is_empty() {
                summary.landed_executions += 1;
                builder.landed_executions += 1;
                if is_slow {
                    summary.slow_landed_executions += 1;
                    builder.slow_landed_executions += 1;
                }
                for link in &obs.landed_links {
                    all_landed_changes.insert(link.change_id.clone());
                    builder.landed_changes.insert(link.change_id.clone());
                    if is_slow {
                        all_slow_landed_changes.insert(link.change_id.clone());
                        builder.slow_landed_changes.insert(link.change_id.clone());
                    }
                    if let Some(tree) = &link.landed_tree {
                        all_landed_trees.insert(tree.clone());
                        builder.landed_trees.insert(tree.clone());
                        if is_slow {
                            all_slow_landed_trees.insert(tree.clone());
                            builder.slow_landed_trees.insert(tree.clone());
                        }
                    } else {
                        join_gaps.missing_landed_tree_links += 1;
                        builder.join_gaps.missing_landed_tree_links += 1;
                    }
                    let advisory_overrun = link.budget_authorization.as_ref().is_some_and(|auth| {
                        auth.budget_acceptance_basis == BudgetAcceptanceBasis::AdvisoryOverrun
                    });
                    let busy_host_explained = link
                        .budget_authorization
                        .as_ref()
                        .is_some_and(|auth| auth.busy_host_explained)
                        || obs
                            .host_evidence
                            .as_ref()
                            .is_some_and(|host| host.excuse_other_cpu_basis_points.is_some());
                    let within_target = match link.budget_authorization.as_ref() {
                        Some(auth) => {
                            auth.budget_acceptance_basis == BudgetAcceptanceBasis::WithinBudget
                                && auth.excess_ms.unwrap_or(0) == 0
                                && auth
                                    .run_ms
                                    .zip(auth.effective_budget_ms)
                                    .is_some_and(|(r, b)| r <= b)
                        }
                        None => obs.excess_ms.is_none(),
                    };
                    let eff_run_ms = link
                        .budget_authorization
                        .as_ref()
                        .and_then(|auth| auth.run_ms)
                        .unwrap_or(run_ms);
                    let eff_budget_ms = link
                        .budget_authorization
                        .as_ref()
                        .and_then(|auth| auth.effective_budget_ms)
                        .unwrap_or(budget_ms);
                    let link_double_target = eff_budget_ms > 0
                        && u128::from(eff_run_ms) >= u128::from(eff_budget_ms) * 2;
                    builder.landed_events.push(LandedObservation {
                        integrated_at: link.integrated_at,
                        integration_event_id: link.integration_event_id.clone(),
                        landed_tree: link.landed_tree.clone(),
                        change_id: link.change_id.clone(),
                        receipt_event_id: obs.receipt_event_id.clone(),
                        advisory_overrun,
                        busy_host_explained,
                        within_target,
                        double_target: link_double_target,
                    });
                }
            }
        }

        summary.distinct_tested_trees = all_tested_trees.len();
        summary.distinct_slow_tested_trees = all_slow_tested_trees.len();
        summary.distinct_landed_trees = all_landed_trees.len();
        summary.distinct_slow_landed_trees = all_slow_landed_trees.len();
        summary.affected_changes = all_affected_changes.len();
        summary.slow_affected_changes = all_slow_affected_changes.len();
        summary.landed_changes = all_landed_changes.len();
        summary.slow_landed_changes = all_slow_landed_changes.len();

        let mut groups = Vec::with_capacity(group_builders.len());
        let mut performance_items = Vec::new();
        for (key, builder) in group_builders {
            let replaced = !current_declarations.is_empty()
                && current_declarations
                    .get(&key.gate)
                    .is_none_or(|current| !current.matches_group(&key));
            let (group, item) = builder.finish(key, replaced);
            groups.push(group);
            if let Some(item) = item {
                performance_items.push(item);
            }
        }
        groups.sort_by(|a, b| {
            (
                std::cmp::Reverse(a.slow_passes),
                std::cmp::Reverse(a.qualifying_passes),
                &a.key,
            )
                .cmp(&(
                    std::cmp::Reverse(b.slow_passes),
                    std::cmp::Reverse(b.qualifying_passes),
                    &b.key,
                ))
        });
        performance_items.sort_by(|a, b| {
            (
                a.state,
                std::cmp::Reverse(a.priority),
                std::cmp::Reverse(a.recent_unexplained_advisory_trees),
                std::cmp::Reverse(a.last_seen),
                &a.key,
            )
                .cmp(&(
                    b.state,
                    std::cmp::Reverse(b.priority),
                    std::cmp::Reverse(b.recent_unexplained_advisory_trees),
                    std::cmp::Reverse(b.last_seen),
                    &b.key,
                ))
        });

        Analysis {
            observations,
            report: Report {
                summary,
                groups,
                performance_items,
                excluded_landings,
                join_gaps,
            },
        }
    }
}

#[derive(Debug, Clone)]
struct LandedObservation {
    integrated_at: DateTime<Utc>,
    integration_event_id: String,
    landed_tree: Option<String>,
    change_id: String,
    receipt_event_id: String,
    advisory_overrun: bool,
    busy_host_explained: bool,
    within_target: bool,
    double_target: bool,
}

struct GroupBuilder {
    command: String,
    origins: BTreeSet<String>,
    distinct_executions: usize,
    qualifying_passes: usize,
    on_time_passes: usize,
    slow_passes: usize,
    slow_by_outcome: SlowBreakdown,
    double_target_runs: usize,
    excluded: ExcludedExecutions,
    tested_trees: BTreeSet<String>,
    slow_tested_trees: BTreeSet<String>,
    landed_trees: BTreeSet<String>,
    slow_landed_trees: BTreeSet<String>,
    landed_executions: usize,
    slow_landed_executions: usize,
    affected_changes: BTreeSet<String>,
    slow_affected_changes: BTreeSet<String>,
    landed_changes: BTreeSet<String>,
    slow_landed_changes: BTreeSet<String>,
    worst_run_ms: Option<u64>,
    peak_excess_ms: Option<u64>,
    first_seen: Option<DateTime<Utc>>,
    last_seen: Option<DateTime<Utc>>,
    last_slow: Option<ObservationRef>,
    peak_slow: Option<ObservationRef>,
    join_gaps: GroupJoinGaps,
    landed_events: Vec<LandedObservation>,
}

impl GroupBuilder {
    fn new(command: String) -> Self {
        Self {
            command,
            origins: BTreeSet::new(),
            distinct_executions: 0,
            qualifying_passes: 0,
            on_time_passes: 0,
            slow_passes: 0,
            slow_by_outcome: SlowBreakdown::default(),
            double_target_runs: 0,
            excluded: ExcludedExecutions::default(),
            tested_trees: BTreeSet::new(),
            slow_tested_trees: BTreeSet::new(),
            landed_trees: BTreeSet::new(),
            slow_landed_trees: BTreeSet::new(),
            landed_executions: 0,
            slow_landed_executions: 0,
            affected_changes: BTreeSet::new(),
            slow_affected_changes: BTreeSet::new(),
            landed_changes: BTreeSet::new(),
            slow_landed_changes: BTreeSet::new(),
            worst_run_ms: None,
            peak_excess_ms: None,
            first_seen: None,
            last_seen: None,
            last_slow: None,
            peak_slow: None,
            join_gaps: GroupJoinGaps::default(),
            landed_events: Vec::new(),
        }
    }

    fn finish(mut self, key: GroupKey, replaced: bool) -> (GroupSummary, Option<PerformanceItem>) {
        let performance_item = self.derive_performance_item(&key, replaced);
        let summary = GroupSummary {
            key,
            command: self.command,
            replaced,
            origins: self.origins.into_iter().collect(),
            distinct_executions: self.distinct_executions,
            qualifying_passes: self.qualifying_passes,
            on_time_passes: self.on_time_passes,
            slow_passes: self.slow_passes,
            slow_by_outcome: self.slow_by_outcome,
            double_target_runs: self.double_target_runs,
            excluded: self.excluded,
            distinct_tested_trees: self.tested_trees.len(),
            distinct_slow_tested_trees: self.slow_tested_trees.len(),
            distinct_landed_trees: self.landed_trees.len(),
            distinct_slow_landed_trees: self.slow_landed_trees.len(),
            landed_executions: self.landed_executions,
            slow_landed_executions: self.slow_landed_executions,
            affected_changes: self.affected_changes.into_iter().collect(),
            slow_affected_changes: self.slow_affected_changes.into_iter().collect(),
            landed_changes: self.landed_changes.into_iter().collect(),
            slow_landed_changes: self.slow_landed_changes.into_iter().collect(),
            worst_run_ms: self.worst_run_ms,
            peak_excess_ms: self.peak_excess_ms,
            first_seen: self.first_seen,
            last_seen: self.last_seen,
            last_slow: self.last_slow,
            peak_slow: self.peak_slow,
            join_gaps: self.join_gaps,
        };
        (summary, performance_item)
    }

    fn derive_performance_item(
        &mut self,
        key: &GroupKey,
        replaced: bool,
    ) -> Option<PerformanceItem> {
        self.landed_events.sort_by(|a, b| {
            (
                a.integrated_at,
                a.integration_event_id.as_str(),
                a.landed_tree.as_deref(),
                a.change_id.as_str(),
                a.receipt_event_id.as_str(),
            )
                .cmp(&(
                    b.integrated_at,
                    b.integration_event_id.as_str(),
                    b.landed_tree.as_deref(),
                    b.change_id.as_str(),
                    b.receipt_event_id.as_str(),
                ))
        });

        let mut advisory_landings: BTreeSet<String> = BTreeSet::new();
        let mut advisory_changes: BTreeSet<String> = BTreeSet::new();
        let mut advisory_receipts: BTreeSet<String> = BTreeSet::new();
        for ev in &self.landed_events {
            if ev.advisory_overrun {
                advisory_landings.insert(ev.integration_event_id.clone());
                advisory_changes.insert(ev.change_id.clone());
                advisory_receipts.insert(ev.receipt_event_id.clone());
            }
        }
        if advisory_landings.is_empty() {
            return None;
        }

        // One position per distinct landed tree, fixed by the first qualifying
        // landing of that tree. Reuse, retries, and shared members cannot fill
        // the window or advance recovery. Missing-tree landings can open/reopen
        // an item on advisory overrun but can never establish recovery.
        #[derive(Clone)]
        struct TreeSlot {
            advisory_overrun: bool,
            busy_host_explained: bool,
        }
        let mut seen_trees: BTreeSet<String> = BTreeSet::new();
        let mut seen_missing_events: BTreeSet<String> = BTreeSet::new();
        let mut tree_slots: Vec<TreeSlot> = Vec::new();
        let mut state: Option<PerformanceItemState> = None;
        let mut opened_at: Option<DateTime<Utc>> = None;
        let mut recovered_at: Option<DateTime<Utc>> = None;
        let mut reopened_count: usize = 0;
        let mut last_reopened_at: Option<DateTime<Utc>> = None;
        let mut consecutive_within_target_trees: usize = 0;
        let mut lifetime_advisory_overrun_trees: usize = 0;
        let mut lifetime_unexplained_advisory_trees: usize = 0;
        let mut lifetime_busy_host_advisory_trees: usize = 0;
        let mut active_spell_has_double_target = false;

        for ev in &self.landed_events {
            let has_tree = match ev.landed_tree.as_deref() {
                Some(tree) => {
                    if !seen_trees.insert(tree.to_string()) {
                        continue;
                    }
                    true
                }
                None => {
                    if !seen_missing_events.insert(ev.integration_event_id.clone()) {
                        continue;
                    }
                    false
                }
            };

            if has_tree {
                tree_slots.push(TreeSlot {
                    advisory_overrun: ev.advisory_overrun,
                    busy_host_explained: ev.busy_host_explained,
                });
            }

            if ev.advisory_overrun {
                if has_tree {
                    lifetime_advisory_overrun_trees += 1;
                    if ev.busy_host_explained {
                        lifetime_busy_host_advisory_trees += 1;
                    } else {
                        lifetime_unexplained_advisory_trees += 1;
                    }
                }
                consecutive_within_target_trees = 0;
                match state {
                    None => {
                        state = Some(PerformanceItemState::Active);
                        opened_at = Some(ev.integrated_at);
                        active_spell_has_double_target = ev.double_target;
                    }
                    Some(PerformanceItemState::Active) => {
                        active_spell_has_double_target |= ev.double_target;
                    }
                    Some(PerformanceItemState::Recovered) => {
                        state = Some(PerformanceItemState::Active);
                        reopened_count += 1;
                        last_reopened_at = Some(ev.integrated_at);
                        recovered_at = None;
                        active_spell_has_double_target = ev.double_target;
                    }
                }
            } else if has_tree && ev.within_target {
                match state {
                    Some(PerformanceItemState::Active) => {
                        consecutive_within_target_trees += 1;
                        if consecutive_within_target_trees >= RECOVERY_CONSECUTIVE_TREES {
                            state = Some(PerformanceItemState::Recovered);
                            recovered_at = Some(ev.integrated_at);
                            active_spell_has_double_target = false;
                        }
                    }
                    Some(PerformanceItemState::Recovered) => {
                        consecutive_within_target_trees += 1;
                    }
                    None => {}
                }
            } else {
                // Missing-tree or non-within-target evidence cannot establish recovery.
                if state == Some(PerformanceItemState::Active) {
                    consecutive_within_target_trees = 0;
                }
            }
        }

        let state = state?;
        let opened_at = opened_at?;
        let window_start = tree_slots.len().saturating_sub(RECENT_LANDED_TREE_WINDOW);
        let window = &tree_slots[window_start..];
        let recent_window_trees = window.len();
        let recent_advisory_overrun_trees = window.iter().filter(|s| s.advisory_overrun).count();
        let recent_unexplained_advisory_trees = window
            .iter()
            .filter(|s| s.advisory_overrun && !s.busy_host_explained)
            .count();
        let recent_busy_host_advisory_trees = window
            .iter()
            .filter(|s| s.advisory_overrun && s.busy_host_explained)
            .count();

        let mut priority_reasons = Vec::new();
        if state == PerformanceItemState::Active {
            if recent_unexplained_advisory_trees >= PRIORITY_UNEXPLAINED_THRESHOLD {
                priority_reasons.push(PriorityReason::RecurringUnexplained);
            }
            if active_spell_has_double_target {
                priority_reasons.push(PriorityReason::DoubleTargetRun);
            }
        }
        let priority = !priority_reasons.is_empty();

        Some(PerformanceItem {
            key: key.clone(),
            command: self.command.clone(),
            state,
            replaced,
            priority,
            priority_reasons,
            opened_at,
            last_seen: self.last_seen.unwrap_or(opened_at),
            recovered_at,
            reopened_count,
            last_reopened_at,
            consecutive_within_target_trees,
            recovery_threshold: RECOVERY_CONSECUTIVE_TREES,
            recent_window_limit: RECENT_LANDED_TREE_WINDOW,
            recent_window_trees,
            recent_advisory_overrun_trees,
            recent_unexplained_advisory_trees,
            recent_busy_host_advisory_trees,
            lifetime_advisory_overrun_trees,
            lifetime_unexplained_advisory_trees,
            lifetime_busy_host_advisory_trees,
            lifetime_advisory_landings: advisory_landings.len(),
            lifetime_slow_executions: self.slow_passes,
            lifetime_double_target_runs: self.double_target_runs,
            affected_changes: advisory_changes.into_iter().collect(),
            worst_run_ms: self.worst_run_ms,
            peak_excess_ms: self.peak_excess_ms,
            receipt_links: advisory_receipts.into_iter().collect(),
            last_slow: self.last_slow.clone(),
            peak_slow: self.peak_slow.clone(),
            join_gaps: self.join_gaps.clone(),
        })
    }
}

#[derive(Clone, Copy)]
enum ExclusionReason {
    Attested,
    TimedOut,
    NotAdmitted,
    Failed,
    Unmeasured,
}

fn exclusion_reason(obs: &Observation) -> Option<ExclusionReason> {
    if obs.attested {
        Some(ExclusionReason::Attested)
    } else if obs.timed_out {
        Some(ExclusionReason::TimedOut)
    } else if obs.result == VerifyResult::NotAdmitted {
        Some(ExclusionReason::NotAdmitted)
    } else if obs.result != VerifyResult::Pass
        || (obs.source == ExecutionSource::Integration && obs.exit_code != Some(0))
    {
        Some(ExclusionReason::Failed)
    } else if obs.run_ms.is_none() {
        Some(ExclusionReason::Unmeasured)
    } else {
        None
    }
}

fn record_exclusion(target: &mut ExcludedExecutions, reason: ExclusionReason) {
    match reason {
        ExclusionReason::Attested => target.attested += 1,
        ExclusionReason::TimedOut => target.timed_out += 1,
        ExclusionReason::NotAdmitted => target.not_admitted += 1,
        ExclusionReason::Failed => target.failed += 1,
        ExclusionReason::Unmeasured => target.unmeasured += 1,
    }
}

fn record_slow_outcome(target: &mut SlowBreakdown, outcome: AtRunOutcome) {
    match outcome {
        AtRunOutcome::Excused => target.excused += 1,
        AtRunOutcome::Suspended => target.suspended += 1,
        AtRunOutcome::AdvisoryOverrun => target.advisory_overrun += 1,
        AtRunOutcome::OverBudget => target.over_budget += 1,
        _ => target.other += 1,
    }
}

fn is_eligible_for_landing_link(exec: &RawExecution) -> bool {
    if exec.attested || exec.timed_out || exec.result != VerifyResult::Pass {
        return false;
    }
    if exec.source == ExecutionSource::Integration && exec.exit_code != Some(0) {
        return false;
    }
    true
}

fn resolve_declaration_digest(
    declaration: Option<&str>,
    timing: &VerificationTiming,
    command_digest: &str,
) -> (String, DeclarationSource) {
    if let Some(decl) = declaration.filter(|d| !d.is_empty()) {
        return (decl.to_string(), DeclarationSource::Declaration);
    }
    if let Some(work_id) = timing
        .work_identity
        .as_deref()
        .filter(|w| !w.declaration.is_empty())
    {
        return (work_id.declaration.clone(), DeclarationSource::WorkIdentity);
    }
    (command_digest.to_string(), DeclarationSource::CommandDigest)
}

fn compute_strict_excess(run_ms: Option<u64>, budget_ms: Option<u64>) -> Option<u64> {
    let run = run_ms?;
    let budget = budget_ms.filter(|b| *b > 0)?;
    run.checked_sub(budget).filter(|excess| *excess > 0)
}

fn sha256_digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

fn short_digest(digest: &str) -> &str {
    let body = digest.strip_prefix("sha256:").unwrap_or(digest);
    &body[..body.len().min(12)]
}

fn format_ms(ms: u64) -> String {
    format!("{:.3}s", ms as f64 / 1000.0)
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate_budget::BudgetJudgement;
    use crate::gate_suspension::Suspension;
    use crate::gate_work::Excuse;
    use crate::model::{
        AuthorizationBasis, LandedMember, LandingPin, NormalizedPolicy, PublicationGateResult,
    };

    fn ts(sec: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_794_600_000 + sec, 0).unwrap()
    }

    fn base_event(
        repo: &str,
        change_id: &str,
        event_id: &str,
        sec: i64,
        payload: Payload,
    ) -> Event {
        let mut event: Event = serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": event_id,
            "repository_id": repo,
            "change_id": change_id,
            "actor": "tester",
            "created_at": ts(sec),
            "event_type": "landing-abandoned",
            "attempt": "placeholder",
            "reason": "placeholder",
        }))
        .unwrap();
        event.payload = payload;
        event
    }

    fn change_opened(
        repo: &str,
        change_id: &str,
        event_id: &str,
        sec: i64,
        branch: &str,
        target: &str,
    ) -> Event {
        serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": event_id,
            "repository_id": repo,
            "change_id": change_id,
            "actor": "tester",
            "created_at": ts(sec),
            "event_type": "change-opened",
            "slug": change_id,
            "title": change_id,
            "profile": "local",
            "target_branch": target,
            "branch": branch,
            "base": "b0",
        }))
        .unwrap()
    }

    fn judgement(budget_ms: u64, run_ms: Option<u64>, verdict: BudgetVerdict) -> BudgetJudgement {
        let excuse = (verdict == BudgetVerdict::Excused).then(|| {
            Box::new(Excuse {
                instructions: 1000,
                reference_instructions: 1000,
                reference_event_id: "ev-ref".into(),
                other_cpu_basis_points: 5000,
            })
        });
        let suspension = (verdict == BudgetVerdict::Suspended).then(|| {
            Box::new(Suspension {
                event_id: "ev-susp".into(),
                actor: "operator".into(),
                reason: "busy".into(),
                since: ts(0),
                until: ts(3600),
                gates: vec!["invariants".into()],
            })
        });
        BudgetJudgement {
            excuse,
            suspension,
            raise_allowance_ms: None,
            raise_budget_max_ms: None,
            budget_mode: None,
            budget_acceptance_basis: None,
            verdict,
            budget_ms: Some(budget_ms),
            run_ms,
            excess_ms: run_ms.map(|r| r.saturating_sub(budget_ms)),
            sources: vec![BudgetSource {
                milliseconds: budget_ms,
                source: ".arc/gates.toml".into(),
            }],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn verification_event(
        repo: &str,
        change_id: &str,
        event_id: &str,
        sec: i64,
        gate: &str,
        declaration: Option<&str>,
        command: &str,
        run_id: Option<&str>,
        tested_tree: Option<&str>,
        result: VerifyResult,
        exit_code: Option<i32>,
        timed_out: bool,
        attested: bool,
        run_ms: Option<u64>,
        budget: Option<BudgetJudgement>,
    ) -> Event {
        let timing = VerificationTiming {
            run_ms,
            budget_at_run: budget.map(Box::new),
            load_average: Some([2.5, 2.0, 1.5]),
            core_count: Some(8),
            cpu_user_ms: Some(400),
            cpu_system_ms: Some(100),
            ..Default::default()
        };
        base_event(
            repo,
            change_id,
            event_id,
            sec,
            Payload::VerificationRecorded {
                declaration: declaration.map(str::to_owned),
                gate: Some(gate.to_string()),
                command: command.to_string(),
                revision: format!("rev-{event_id}"),
                result,
                exit_code,
                duration_ms: run_ms,
                timing,
                output_tail: None,
                output_artifact: None,
                timed_out,
                timeout_seconds: None,
                hostname: "host-a".to_string(),
                attested,
                run_id: run_id.map(str::to_owned),
                probe: None,
                runner: None,
                environment: None,
                note: None,
                falsification: None,
                falsification_inferred: None,
                tested_tree: tested_tree.map(str::to_owned),
                worktree_dirty: Some(false),
                worktree_dirty_tracked: Some(false),
                worktree_dirty_untracked: Some(false),
                tree_moved: false,
                tree: tested_tree.map(str::to_owned),
                against_target: None,
                target_revision: None,
                landing: None,
            },
        )
    }

    fn auth_basis(gate_evidence: BTreeMap<String, String>) -> AuthorizationBasis {
        AuthorizationBasis {
            reviewed_with_findings: None,
            replayed_approval: None,
            budget_rules: None,
            selected_verdict_provenance: None,
            verdict_event_id: Some("ev-verdict".into()),
            external_verdict: None,
            gate_evidence,
            gate_budget_authorizations: BTreeMap::new(),
            prerequisites: Vec::new(),
            provisional_prerequisites: Vec::new(),
            blocking_findings: Vec::new(),
            holds: Vec::new(),
            gates: BTreeMap::new(),
            policy: NormalizedPolicy {
                replica: Default::default(),
                forbid_self_approval: false,
                require_declared_actor: false,
                provenance_git_identity: "tester".into(),
                declared_by: BTreeMap::new(),
            },
            danger: None,
            audit_debt_event_id: None,
            verdict_provisional: None,
        }
    }

    /// Claim: genuine re-executions on the same tree produce distinct
    /// observations in one comparable group, and exact budget equality
    /// (`run_ms == budget_ms`) is strictly on-time with `excess_ms = None`.
    #[test]
    fn repeated_runs_on_same_tree_and_strict_excess_boundary() {
        let events = vec![
            change_opened("repo-1", "chg-a", "01", 1, "arc/chg-a", "master"),
            // Exact equality: 10_000 == 10_000 -> NOT slow!
            verification_event(
                "repo-1",
                "chg-a",
                "02",
                2,
                "invariants",
                Some("sha256:decl-1"),
                "test-cmd",
                Some("run-1"),
                Some("tree-same"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(10_000),
                Some(judgement(10_000, Some(10_000), BudgetVerdict::WithinBudget)),
            ),
            // +1ms over budget (refused/over-budget) on the same tree
            verification_event(
                "repo-1",
                "chg-a",
                "03",
                3,
                "invariants",
                Some("sha256:decl-1"),
                "test-cmd",
                Some("run-2"),
                Some("tree-same"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(10_001),
                Some(judgement(10_000, Some(10_001), BudgetVerdict::OverBudget)),
            ),
            // Excused slow run on the same tree
            verification_event(
                "repo-1",
                "chg-a",
                "04",
                4,
                "invariants",
                Some("sha256:decl-1"),
                "test-cmd",
                Some("run-3"),
                Some("tree-same"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(15_000),
                Some(judgement(10_000, Some(15_000), BudgetVerdict::Excused)),
            ),
            // Suspended slow run on the same tree
            verification_event(
                "repo-1",
                "chg-a",
                "05",
                5,
                "invariants",
                Some("sha256:decl-1"),
                "test-cmd",
                Some("run-4"),
                Some("tree-same"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(12_000),
                Some(judgement(10_000, Some(12_000), BudgetVerdict::Suspended)),
            ),
        ];

        let mut collector = Collector::new();
        for event in &events {
            collector.observe_event(event);
        }
        let analysis = collector.finish();
        assert_eq!(analysis.observations.len(), 4);
        assert_eq!(analysis.observations[0].excess_ms, None);
        assert_eq!(analysis.observations[1].excess_ms, Some(1));
        assert_eq!(analysis.observations[2].excess_ms, Some(5_000));
        assert_eq!(analysis.observations[3].excess_ms, Some(2_000));

        assert_eq!(analysis.report.groups.len(), 1);
        let group = &analysis.report.groups[0];
        assert_eq!(group.distinct_executions, 4);
        assert_eq!(group.qualifying_passes, 4);
        assert_eq!(group.on_time_passes, 1);
        assert_eq!(group.slow_passes, 3);
        assert_eq!(group.slow_by_outcome.over_budget, 1);
        assert_eq!(group.slow_by_outcome.excused, 1);
        assert_eq!(group.slow_by_outcome.suspended, 1);
        assert_eq!(group.distinct_tested_trees, 1);
        assert_eq!(group.distinct_slow_tested_trees, 1);
        assert_eq!(group.distinct_landed_trees, 0);
        assert_eq!(group.peak_excess_ms, Some(5_000));
        assert_eq!(
            group
                .peak_slow
                .as_ref()
                .and_then(|o| o.host_evidence.as_ref())
                .and_then(|h| h.excuse_other_cpu_basis_points),
            Some(5000)
        );
        assert_eq!(
            group
                .last_slow
                .as_ref()
                .and_then(|o| o.host_evidence.as_ref())
                .and_then(|h| h.suspension_event_id.as_deref()),
            Some("ev-susp")
        );
    }

    /// Claim: imported duplicate receipts, exact reuse, publication retries
    /// (`work_copied`), and shared multi-member landings count each real
    /// command execution once while linking every affected member and counting
    /// the shared landed tree once.
    #[test]
    fn deduplicates_imports_reuse_publication_retries_and_shared_landings() {
        let mut events = vec![
            change_opened("repo-1", "m1", "01", 1, "arc/m1", "master"),
            change_opened("repo-1", "m2", "02", 2, "arc/m2", "arc/m1"),
            change_opened("repo-1", "m3", "03", 3, "arc/m3", "arc/m2"),
            // Single slow excused execution at the shared landing head
            verification_event(
                "repo-1",
                "m3",
                "04",
                4,
                "invariants",
                Some("sha256:decl-1"),
                "test-cmd",
                Some("run-shared"),
                Some("tree-landed-1"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(14_000),
                Some(judgement(10_000, Some(14_000), BudgetVerdict::Excused)),
            ),
            // Imported duplicate of the exact same (origin, gate, run_id) on another change
            verification_event(
                "repo-1",
                "m2",
                "05",
                5,
                "invariants",
                Some("sha256:decl-1"),
                "test-cmd",
                Some("run-shared"),
                Some("tree-landed-1"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(14_000),
                Some(judgement(10_000, Some(14_000), BudgetVerdict::Excused)),
            ),
            // Reuse event referencing the receipt from another change
            base_event(
                "repo-1",
                "m1",
                "06",
                6,
                Payload::VerificationReused {
                    run_id: "run-reuse".into(),
                    gate: "invariants".into(),
                    revision: "rev-04".into(),
                    tree: Some("tree-landed-1".into()),
                    evidence_event_id: "04".into(),
                    delta: None,
                },
            ),
            // Shared 3-member LandingCompleted citing receipt "04" for all 3 members
            base_event(
                "repo-1",
                "repository",
                "07",
                7,
                Payload::LandingCompleted {
                    attempt: "land-1".into(),
                    target_branch: "master".into(),
                    target_before: "b0".into(),
                    target_after: "c3".into(),
                    tree: "tree-landed-1".into(),
                    gate_evidence: BTreeMap::from([("invariants".into(), "04".into())]),
                    members: ["m1", "m2", "m3"]
                        .into_iter()
                        .enumerate()
                        .map(|(i, cid)| LandedMember {
                            change_id: cid.into(),
                            closure_event_id: format!("cl-{i}"),
                            source_patchset_id: format!("ps-{i}"),
                            source_head: format!("h-{i}"),
                            range_base: format!("rb-{i}"),
                            integrated_commit: format!("c-{}", i + 1),
                            authorization: auth_basis(BTreeMap::from([(
                                "invariants".into(),
                                "04".into(),
                            )])),
                            debt: None,
                        })
                        .collect(),
                    started_at: Some(ts(6)),
                    stage_timings: None,
                },
            ),
            // Genuine publication pass (slow over-budget)
            base_event(
                "repo-1",
                "repository",
                "08",
                8,
                Payload::PublicationVerified {
                    retention_ref: "refs/arc/pub/1".into(),
                    target: "master".into(),
                    revision: "c3".into(),
                    tree: "tree-landed-1".into(),
                    profile: "local".into(),
                    gates: BTreeMap::from([(
                        "release".into(),
                        PublicationGateResult {
                            output_artifact: None,
                            timing: VerificationTiming {
                                run_ms: Some(12_000),
                                budget_at_run: Some(Box::new(judgement(
                                    10_000,
                                    Some(12_000),
                                    BudgetVerdict::OverBudget,
                                ))),
                                ..Default::default()
                            },
                            hostname: Some("host-a".into()),
                            command: "pub-cmd".into(),
                            timeout_seconds: None,
                            environment: None,
                            result: VerifyResult::Pass,
                        },
                    )]),
                    result: VerifyResult::Pass,
                    budget_accepted: Some(false),
                    declarations: "pub-decl".into(),
                },
            ),
            // Publication retry copying the prior pass (`work_copied = true`)
            base_event(
                "repo-1",
                "repository",
                "09",
                9,
                Payload::PublicationVerified {
                    retention_ref: "refs/arc/pub/2".into(),
                    target: "master".into(),
                    revision: "c3".into(),
                    tree: "tree-landed-1".into(),
                    profile: "local".into(),
                    gates: BTreeMap::from([(
                        "release".into(),
                        PublicationGateResult {
                            output_artifact: None,
                            timing: VerificationTiming {
                                work_copied: true,
                                run_ms: Some(12_000),
                                budget_at_run: Some(Box::new(judgement(
                                    10_000,
                                    Some(12_000),
                                    BudgetVerdict::OverBudget,
                                ))),
                                ..Default::default()
                            },
                            hostname: Some("host-a".into()),
                            command: "pub-cmd".into(),
                            timeout_seconds: None,
                            environment: None,
                            result: VerifyResult::Pass,
                        },
                    )]),
                    result: VerifyResult::Pass,
                    budget_accepted: Some(false),
                    declarations: "pub-decl".into(),
                },
            ),
        ];

        // Forward order
        let mut forward = Collector::new();
        for event in &events {
            forward.observe_event(event);
        }
        let forward_analysis = forward.finish();

        // Reversed + replayed twice to prove replay/import-order idempotency!
        events.reverse();
        let mut reversed = Collector::new();
        for event in &events {
            reversed.observe_event(event);
        }
        for event in &events {
            reversed.observe_event(event);
        }
        let reversed_analysis = reversed.finish();
        assert_eq!(forward_analysis, reversed_analysis);

        assert_eq!(forward_analysis.observations.len(), 2);
        let inv = forward_analysis
            .report
            .groups
            .iter()
            .find(|g| g.key.gate == "invariants")
            .unwrap();
        assert_eq!(inv.distinct_executions, 1);
        assert_eq!(inv.qualifying_passes, 1);
        assert_eq!(inv.slow_passes, 1);
        assert_eq!(inv.distinct_tested_trees, 1);
        assert_eq!(inv.distinct_landed_trees, 1);
        assert_eq!(inv.distinct_slow_landed_trees, 1);
        assert_eq!(inv.landed_executions, 1);
        assert_eq!(inv.affected_changes, vec!["m1", "m2", "m3"]);
        assert_eq!(inv.landed_changes, vec!["m1", "m2", "m3"]);
        assert_eq!(inv.slow_landed_changes, vec!["m1", "m2", "m3"]);

        let pub_group = forward_analysis
            .report
            .groups
            .iter()
            .find(|g| g.key.gate == "release")
            .unwrap();
        assert_eq!(pub_group.distinct_executions, 1);
        assert_eq!(pub_group.slow_passes, 1);
        assert_eq!(
            forward_analysis
                .report
                .join_gaps
                .missing_copied_publication_origins,
            0
        );
    }

    /// Claim: changing a declaration, command, budget, or target starts a
    /// distinct comparable gate group; changing session, model, or commit does
    /// not.
    #[test]
    fn changed_declaration_command_or_budget_splits_groups() {
        let mut e1 = verification_event(
            "repo-1",
            "c1",
            "02",
            2,
            "invariants",
            Some("sha256:decl-a"),
            "cmd-1",
            Some("run-1"),
            Some("t1"),
            VerifyResult::Pass,
            Some(0),
            false,
            false,
            Some(12_000),
            Some(judgement(10_000, Some(12_000), BudgetVerdict::OverBudget)),
        );
        e1.model = Some("model-alpha".into());
        e1.session = Some("sess-1".into());

        // Same group despite different model, session, commit, change, run_id
        let mut e2 = verification_event(
            "repo-1",
            "c2",
            "04",
            4,
            "invariants",
            Some("sha256:decl-a"),
            "cmd-1",
            Some("run-2"),
            Some("t2"),
            VerifyResult::Pass,
            Some(0),
            false,
            false,
            Some(13_000),
            Some(judgement(10_000, Some(13_000), BudgetVerdict::OverBudget)),
        );
        e2.model = Some("model-beta".into());
        e2.session = Some("sess-2".into());

        // Different budget -> distinct group
        let e3 = verification_event(
            "repo-1",
            "c2",
            "05",
            5,
            "invariants",
            Some("sha256:decl-a"),
            "cmd-1",
            Some("run-3"),
            Some("t3"),
            VerifyResult::Pass,
            Some(0),
            false,
            false,
            Some(22_000),
            Some(judgement(20_000, Some(22_000), BudgetVerdict::OverBudget)),
        );

        // Different declaration -> distinct group
        let e4 = verification_event(
            "repo-1",
            "c2",
            "06",
            6,
            "invariants",
            Some("sha256:decl-b"),
            "cmd-2",
            Some("run-4"),
            Some("t4"),
            VerifyResult::Pass,
            Some(0),
            false,
            false,
            Some(11_000),
            Some(judgement(10_000, Some(11_000), BudgetVerdict::OverBudget)),
        );

        let mut collector = Collector::new();
        collector.observe_event(&change_opened("repo-1", "c1", "01", 1, "arc/c1", "master"));
        collector.observe_event(&change_opened("repo-1", "c2", "03", 3, "arc/c2", "master"));
        for ev in [&e1, &e2, &e3, &e4] {
            collector.observe_event(ev);
        }
        let analysis = collector.finish();
        assert_eq!(analysis.report.groups.len(), 3);
        let group_a10 = analysis
            .report
            .groups
            .iter()
            .find(|g| g.key.declaration_digest == "sha256:decl-a" && g.key.budget_ms == 10_000)
            .unwrap();
        assert_eq!(group_a10.qualifying_passes, 2);
        assert_eq!(group_a10.affected_changes, vec!["c1", "c2"]);
    }

    /// Claim: failures, timeouts, attestations, unmeasured runs, and
    /// abandoned/interrupted/speculative landing attempts are excluded from
    /// qualifying passes and landing counts, while missing history, missing
    /// run IDs, asserted/legacy integrations, and absent receipt links surface
    /// as explicit join gaps.
    #[test]
    fn excludes_non_qualifying_runs_and_surfaces_join_gaps() {
        let events = vec![
            // No ChangeOpened for "orphan" -> missing_target_branch_executions!
            // Legacy event with no run_id and no tested_tree
            verification_event(
                "repo-1",
                "orphan",
                "01",
                1,
                "invariants",
                None,
                "cmd-legacy",
                None,
                None,
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(12_000),
                Some(judgement(10_000, Some(12_000), BudgetVerdict::OverBudget)),
            ),
            // Failed command with busy-host excuse -> excluded from passes & slow counts!
            verification_event(
                "repo-1",
                "orphan",
                "02",
                2,
                "invariants",
                None,
                "cmd-legacy",
                Some("run-fail"),
                Some("tree-fail"),
                VerifyResult::Fail,
                Some(1),
                false,
                false,
                Some(15_000),
                Some(judgement(10_000, Some(15_000), BudgetVerdict::Excused)),
            ),
            // Timed out command -> excluded
            verification_event(
                "repo-1",
                "orphan",
                "03",
                3,
                "invariants",
                None,
                "cmd-legacy",
                Some("run-timeout"),
                Some("tree-to"),
                VerifyResult::Fail,
                Some(124),
                true,
                false,
                Some(100_000),
                Some(judgement(10_000, Some(100_000), BudgetVerdict::OverBudget)),
            ),
            // Attested pass -> excluded
            verification_event(
                "repo-1",
                "orphan",
                "04",
                4,
                "invariants",
                None,
                "cmd-legacy",
                Some("run-attest"),
                Some("tree-att"),
                VerifyResult::Pass,
                None,
                false,
                true,
                Some(12_000),
                Some(judgement(10_000, Some(12_000), BudgetVerdict::OverBudget)),
            ),
            // Unmeasured pass -> excluded
            verification_event(
                "repo-1",
                "orphan",
                "05",
                5,
                "invariants",
                None,
                "cmd-legacy",
                Some("run-unmeasured"),
                Some("tree-unm"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                None,
                Some(judgement(10_000, None, BudgetVerdict::Unmeasured)),
            ),
            // Interrupted landing attempt (LandingPrepared with no LandingCompleted/Abandoned)
            base_event(
                "repo-1",
                "repository",
                "06",
                6,
                Payload::LandingPrepared {
                    attempt: "land-interrupted".into(),
                    target_branch: "master".into(),
                    target_before: "b0".into(),
                    members: vec![LandingPin {
                        change_id: "orphan".into(),
                        patchset_id: "ps-1".into(),
                        base: "b0".into(),
                        head: "h1".into(),
                        brief_digest: None,
                    }],
                    parent: None,
                },
            ),
            // Abandoned landing attempt
            base_event(
                "repo-1",
                "repository",
                "07",
                7,
                Payload::LandingPrepared {
                    attempt: "land-abandoned".into(),
                    target_branch: "master".into(),
                    target_before: "b0".into(),
                    members: Vec::new(),
                    parent: None,
                },
            ),
            base_event(
                "repo-1",
                "repository",
                "08",
                8,
                Payload::LandingAbandoned {
                    attempt: "land-abandoned".into(),
                    reason: "gate refused".into(),
                },
            ),
            // Historical integration without direct receipt link (asserted)
            base_event(
                "repo-1",
                "hist-1",
                "09",
                9,
                Payload::IntegrationAsserted {
                    integrated_commit: "c1".into(),
                    source_patchset_id: "ps-1".into(),
                    source_head: "h1".into(),
                    target_branch: "master".into(),
                    target_before: Some("b0".into()),
                    external_reference: None,
                    correspondence: Vec::new(),
                },
            ),
            // Historical legacy ChangeClosed(Integrated)
            base_event(
                "repo-1",
                "hist-2",
                "10",
                10,
                Payload::ChangeClosed {
                    outcome: Closure::Integrated,
                    integrated_commit: Some("c2".into()),
                    superseded_by: None,
                },
            ),
            // ChangeIntegrated pointing to a missing verification receipt
            base_event(
                "repo-1",
                "hist-3",
                "11",
                11,
                Payload::ChangeIntegrated {
                    authority_grant_event_id: None,
                    provisional_resolutions: Vec::new(),
                    integrated_commit: "c3".into(),
                    source_patchset_id: "ps-3".into(),
                    source_head: "h3".into(),
                    target_branch: "master".into(),
                    target_before: "b0".into(),
                    authorization: Some(auth_basis(BTreeMap::from([(
                        "invariants".into(),
                        "ev-missing-receipt".into(),
                    )]))),
                    already_contained: false,
                    shape: None,
                    started_at: None,
                    landing: None,
                    stage_timings: None,
                },
            ),
            // ChangeIntegrated without authorization basis
            base_event(
                "repo-1",
                "hist-4",
                "12",
                12,
                Payload::ChangeIntegrated {
                    authority_grant_event_id: None,
                    provisional_resolutions: Vec::new(),
                    integrated_commit: "c4".into(),
                    source_patchset_id: "ps-4".into(),
                    source_head: "h4".into(),
                    target_branch: "master".into(),
                    target_before: "b0".into(),
                    authorization: None,
                    already_contained: false,
                    shape: None,
                    started_at: None,
                    landing: None,
                    stage_timings: None,
                },
            ),
        ];

        let mut collector = Collector::new();
        for event in &events {
            collector.observe_event(event);
        }
        let analysis = collector.finish();
        let r = &analysis.report;
        assert_eq!(r.summary.budgeted_executions, 5);
        assert_eq!(r.summary.qualifying_passes, 1);
        assert_eq!(r.summary.slow_passes, 1);
        assert_eq!(r.summary.excluded.failed, 1);
        assert_eq!(r.summary.excluded.timed_out, 1);
        assert_eq!(r.summary.excluded.attested, 1);
        assert_eq!(r.summary.excluded.unmeasured, 1);
        assert_eq!(r.summary.distinct_landed_trees, 0);
        assert_eq!(r.summary.landed_changes, 0);

        assert_eq!(r.excluded_landings.interrupted_attempts, 1);
        assert_eq!(r.excluded_landings.abandoned_attempts, 1);

        assert_eq!(r.join_gaps.missing_run_id_executions, 1);
        assert_eq!(r.join_gaps.missing_tested_tree_executions, 1);
        assert_eq!(r.join_gaps.missing_target_branch_executions, 5);
        assert_eq!(r.join_gaps.asserted_integrations, 1);
        assert_eq!(r.join_gaps.legacy_closed_integrations, 1);
        assert_eq!(r.join_gaps.integrations_without_authorization, 1);
        assert_eq!(r.join_gaps.missing_receipt_links, 1);
        assert_eq!(
            r.join_gaps.missing_receipt_details[0].receipt_event_id,
            "ev-missing-receipt"
        );
    }

    /// Claim: single-pass aggregation scales linearly on a large synthetic
    /// fixture (250 changes, 1,000 executions, 250 integrations) well within a
    /// tight wall-time budget.
    #[test]
    fn large_fixture_single_pass_performance() {
        let mut events = Vec::with_capacity(1500);
        let mut seq = 0i64;
        for c in 0..250usize {
            let cid = format!("chg-{c:04}");
            seq += 1;
            events.push(change_opened(
                "repo-perf",
                &cid,
                &format!("ev-{seq:06}"),
                seq,
                &format!("arc/{cid}"),
                "master",
            ));
            let mut last_receipt = String::new();
            for r in 0..4usize {
                seq += 1;
                let eid = format!("ev-{seq:06}");
                let slow = r == 3;
                let run_ms = if slow { 11_500 } else { 7_500 };
                let verdict = if slow {
                    BudgetVerdict::Excused
                } else {
                    BudgetVerdict::WithinBudget
                };
                events.push(verification_event(
                    "repo-perf",
                    &cid,
                    &eid,
                    seq,
                    "invariants",
                    Some("sha256:decl-perf"),
                    "perf-cmd",
                    Some(&format!("run-{c}-{r}")),
                    Some(&format!("tree-{c}-{r}")),
                    VerifyResult::Pass,
                    Some(0),
                    false,
                    false,
                    Some(run_ms),
                    Some(judgement(10_000, Some(run_ms), verdict)),
                ));
                last_receipt = eid;
            }
            seq += 1;
            events.push(base_event(
                "repo-perf",
                &cid,
                &format!("ev-{seq:06}"),
                seq,
                Payload::ChangeIntegrated {
                    authority_grant_event_id: None,
                    provisional_resolutions: Vec::new(),
                    integrated_commit: format!("commit-{c}"),
                    source_patchset_id: format!("ps-{c}"),
                    source_head: format!("head-{c}"),
                    target_branch: "master".into(),
                    target_before: "b0".into(),
                    authorization: Some(auth_basis(BTreeMap::from([(
                        "invariants".into(),
                        last_receipt,
                    )]))),
                    already_contained: false,
                    shape: None,
                    started_at: None,
                    landing: None,
                    stage_timings: None,
                },
            ));
        }

        let started = std::time::Instant::now();
        let mut collector = Collector::new();
        for event in &events {
            collector.observe_event(event);
        }
        let analysis = collector.finish();
        let elapsed = started.elapsed();

        assert_eq!(analysis.observations.len(), 1000);
        assert_eq!(analysis.report.groups.len(), 1);
        let group = &analysis.report.groups[0];
        assert_eq!(group.qualifying_passes, 1000);
        assert_eq!(group.slow_passes, 250);
        assert_eq!(group.distinct_tested_trees, 1000);
        assert_eq!(group.distinct_landed_trees, 250);
        assert_eq!(group.distinct_slow_landed_trees, 250);
        assert_eq!(group.landed_changes.len(), 250);
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "single-pass aggregation of 1,500 events took too long: {elapsed:?}"
        );
    }

    /// Claim: `with_cutoff` and `collect_read` observe only events at or before
    /// the cutoff timestamp in a single read over a `Store`.
    #[test]
    fn cutoff_filters_later_events_through_ledger_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::for_tests(dir.path());
        let repo = store.repository_id.clone();
        store
            .append_event(&change_opened(&repo, "c1", "01", 10, "arc/c1", "master"))
            .unwrap();
        store
            .append_event(&verification_event(
                &repo,
                "c1",
                "02",
                20,
                "invariants",
                Some("sha256:decl-cut"),
                "cmd-cut",
                Some("run-before"),
                Some("t1"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(11_000),
                Some(judgement(10_000, Some(11_000), BudgetVerdict::OverBudget)),
            ))
            .unwrap();
        store
            .append_event(&verification_event(
                &repo,
                "c1",
                "03",
                30,
                "invariants",
                Some("sha256:decl-cut"),
                "cmd-cut",
                Some("run-after"),
                Some("t2"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(12_000),
                Some(judgement(10_000, Some(12_000), BudgetVerdict::OverBudget)),
            ))
            .unwrap();

        let read = store.read().unwrap();
        let before = Collector::collect_read(&read, Some(ts(20))).unwrap();
        assert_eq!(before.observations.len(), 1);
        assert_eq!(before.observations[0].execution_id, "run-before");
        let full = Collector::collect_read(&read, None).unwrap();
        assert_eq!(full.observations.len(), 2);
    }

    fn advisory_judgement(budget_ms: u64, run_ms: u64, busy_host: bool) -> BudgetJudgement {
        let over = run_ms > budget_ms;
        BudgetJudgement {
            excuse: (over && busy_host).then(|| {
                Box::new(Excuse {
                    reference_event_id: "ref-1".into(),
                    reference_instructions: 1000,
                    instructions: 1000,
                    other_cpu_basis_points: 6000,
                })
            }),
            suspension: None,
            raise_allowance_ms: None,
            raise_budget_max_ms: None,
            budget_mode: Some(BudgetMode::Advisory),
            budget_acceptance_basis: Some(if over {
                BudgetAcceptanceBasis::AdvisoryOverrun
            } else {
                BudgetAcceptanceBasis::WithinBudget
            }),
            verdict: if over {
                BudgetVerdict::AdvisoryOverrun
            } else {
                BudgetVerdict::WithinBudget
            },
            budget_ms: Some(budget_ms),
            run_ms: Some(run_ms),
            excess_ms: Some(run_ms.saturating_sub(budget_ms)),
            sources: Vec::new(),
        }
    }

    fn auth_basis_with_budget(
        gate: &str,
        receipt_id: &str,
        budget_ms: u64,
        run_ms: u64,
        busy_host_explained: bool,
    ) -> AuthorizationBasis {
        let over = run_ms > budget_ms;
        let mut basis = auth_basis(BTreeMap::from([(gate.to_string(), receipt_id.to_string())]));
        basis.gate_budget_authorizations.insert(
            gate.to_string(),
            GateBudgetAuthorization {
                budget_mode: BudgetMode::Advisory,
                effective_mode: BudgetMode::Advisory,
                surface: crate::gate_budget::BudgetSurface::Integration,
                budget_mode_sources: Vec::new(),
                budget_acceptance_basis: if over {
                    BudgetAcceptanceBasis::AdvisoryOverrun
                } else {
                    BudgetAcceptanceBasis::WithinBudget
                },
                effective_budget_ms: Some(budget_ms),
                run_ms: Some(run_ms),
                excess_ms: Some(run_ms.saturating_sub(budget_ms)),
                busy_host_explained,
            },
        );
        basis
    }

    /// Claim: a 30-run synthetic burst on one comparable gate yields 1 group and
    /// exactly 30 distinct observations, while replaying the same receipt 30x
    /// yields exactly 1 observation (D3, D4).
    #[test]
    fn synthetic_burst_of_30_runs_and_30x_receipt_replay_deduplicate_exactly() {
        let mut burst = Collector::new();
        burst.observe_event(&change_opened(
            "repo-1",
            "chg-burst",
            "0001",
            1,
            "arc/b",
            "master",
        ));
        for i in 1..=30_u64 {
            burst.observe_event(&verification_event(
                "repo-1",
                "chg-burst",
                &format!("ev-{i:04}"),
                10 + i as i64,
                "unit",
                Some("sha256:decl-burst"),
                "cargo test",
                Some(&format!("run-{i:04}")),
                Some(&format!("tree-{i:04}")),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(12_000),
                Some(advisory_judgement(10_000, 12_000, false)),
            ));
        }
        let burst_out = burst.finish();
        assert_eq!(burst_out.observations.len(), 30);
        assert_eq!(burst_out.report.groups.len(), 1);
        assert_eq!(burst_out.report.groups[0].distinct_executions, 30);
        assert_eq!(burst_out.report.groups[0].slow_passes, 30);
        assert_eq!(
            burst_out.report.groups[0].slow_by_outcome.advisory_overrun,
            30
        );
        // Late unlanded runs NEVER open an active performance item (D5).
        assert!(burst_out.report.performance_items.is_empty());

        let mut replay = Collector::new();
        replay.observe_event(&change_opened(
            "repo-1",
            "chg-replay",
            "0001",
            1,
            "arc/r",
            "master",
        ));
        for i in 1..=30_u64 {
            replay.observe_event(&verification_event(
                "repo-1",
                "chg-replay",
                &format!("copy-{i:04}"),
                10 + i as i64,
                "unit",
                Some("sha256:decl-replay"),
                "cargo test",
                Some("run-single"),
                Some("tree-same"),
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(12_000),
                Some(advisory_judgement(10_000, 12_000, false)),
            ));
        }
        let replay_out = replay.finish();
        assert_eq!(replay_out.observations.len(), 1);
        assert_eq!(replay_out.report.groups.len(), 1);
        assert_eq!(replay_out.report.groups[0].distinct_executions, 1);
        assert_eq!(replay_out.report.groups[0].slow_passes, 1);
    }

    /// Claim: D4–D6 performance item lifecycle opens on first advisory overrun
    /// landing (never on unlanded runs), keeps 1 slot per distinct landed tree
    /// across shared multi-member landings and reuse, escalates priority on
    /// `>=3/10` unexplained or `>=2x` target, recovers on 5 successive
    /// within-target distinct landed trees (never on missing-tree landings),
    /// reopens preserving history, and labels replaced declarations.
    #[test]
    fn performance_item_lifecycle_priority_recovery_reopening_and_replaced_labels() {
        let mut events = Vec::new();
        let seq = std::cell::Cell::new(1_i64);
        let next_ts = || {
            let t = seq.get();
            seq.set(t + 1);
            t
        };

        // 0. Unlanded slow advisory run -> must NOT open an active item.
        events.push(change_opened(
            "repo-1",
            "unlanded",
            "op-0",
            next_ts(),
            "arc/u",
            "master",
        ));
        events.push(verification_event(
            "repo-1",
            "unlanded",
            "v-unlanded",
            next_ts(),
            "unit",
            Some("sha256:decl-adv"),
            "run-unit",
            Some("run-unlanded"),
            Some("tree-unlanded"),
            VerifyResult::Pass,
            Some(0),
            false,
            false,
            Some(12_000),
            Some(advisory_judgement(10_000, 12_000, false)),
        ));
        let mut c0 = Collector::new();
        for ev in &events {
            c0.observe_event(ev);
        }
        assert!(c0.finish().report.performance_items.is_empty());

        let push_landed = |events: &mut Vec<Event>,
                           change_id: &str,
                           receipt_id: &str,
                           run_id: &str,
                           tree: Option<&str>,
                           run_ms: u64,
                           busy_host: bool| {
            let t_open = next_ts();
            events.push(change_opened(
                "repo-1",
                change_id,
                &format!("open-{change_id}"),
                t_open,
                &format!("arc/{change_id}"),
                "master",
            ));
            let t_v = next_ts();
            events.push(verification_event(
                "repo-1",
                change_id,
                receipt_id,
                t_v,
                "unit",
                Some("sha256:decl-adv"),
                "run-unit",
                Some(run_id),
                tree,
                VerifyResult::Pass,
                Some(0),
                false,
                false,
                Some(run_ms),
                Some(advisory_judgement(10_000, run_ms, busy_host)),
            ));
            let t_i = next_ts();
            events.push(base_event(
                "repo-1",
                change_id,
                &format!("int-{change_id}"),
                t_i,
                Payload::ChangeIntegrated {
                    authority_grant_event_id: None,
                    provisional_resolutions: Vec::new(),
                    integrated_commit: format!("commit-{change_id}"),
                    target_branch: "master".into(),
                    target_before: "base".into(),
                    already_contained: false,
                    shape: None,
                    started_at: None,
                    source_patchset_id: "ps-1".into(),
                    source_head: format!("head-{change_id}"),
                    authorization: Some(auth_basis_with_budget(
                        "unit", receipt_id, 10_000, run_ms, busy_host,
                    )),
                    landing: None,
                    stage_timings: None,
                },
            ));
        };

        // 1. First advisory landing (shared 3-member LandingCompleted on tree-1) -> opens 1 active item, NOT priority yet.
        let t_open = next_ts();
        events.push(change_opened(
            "repo-1", "m1", "op-m1", t_open, "arc/m1", "master",
        ));
        events.push(change_opened(
            "repo-1",
            "m2",
            "op-m2",
            next_ts(),
            "arc/m2",
            "master",
        ));
        events.push(change_opened(
            "repo-1",
            "m3",
            "op-m3",
            next_ts(),
            "arc/m3",
            "master",
        ));
        events.push(verification_event(
            "repo-1",
            "m3",
            "v-shared-1",
            next_ts(),
            "unit",
            Some("sha256:decl-adv"),
            "run-unit",
            Some("run-shared-1"),
            Some("tree-1"),
            VerifyResult::Pass,
            Some(0),
            false,
            false,
            Some(12_000),
            Some(advisory_judgement(10_000, 12_000, false)),
        ));
        let auth1 = auth_basis_with_budget("unit", "v-shared-1", 10_000, 12_000, false);
        events.push(base_event(
            "repo-1",
            "repository",
            "land-shared-1",
            next_ts(),
            Payload::LandingCompleted {
                attempt: "att-1".into(),
                target_branch: "master".into(),
                target_before: "base".into(),
                target_after: "c-m3".into(),
                tree: "tree-1".into(),
                gate_evidence: BTreeMap::from([("unit".into(), "v-shared-1".into())]),
                members: ["m1", "m2", "m3"]
                    .into_iter()
                    .map(|cid| LandedMember {
                        change_id: cid.into(),
                        closure_event_id: format!("cl-{cid}"),
                        source_patchset_id: "ps-1".into(),
                        source_head: format!("h-{cid}"),
                        range_base: "base".into(),
                        integrated_commit: format!("c-{cid}"),
                        authorization: auth1.clone(),
                        debt: None,
                    })
                    .collect(),
                started_at: None,
                stage_timings: None,
            },
        ));
        // Duplicate/reused landing on the SAME tree-1 must NOT occupy a second window slot!
        events.push(change_opened(
            "repo-1",
            "reuse-t1",
            "op-rt1",
            next_ts(),
            "arc/rt1",
            "master",
        ));
        events.push(base_event(
            "repo-1",
            "reuse-t1",
            "int-rt1",
            next_ts(),
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: "c-rt1".into(),
                target_branch: "master".into(),
                target_before: "c-m3".into(),
                already_contained: false,
                shape: None,
                started_at: None,
                source_patchset_id: "ps-1".into(),
                source_head: "h-rt1".into(),
                authorization: Some(auth1.clone()),
                landing: None,
                stage_timings: None,
            },
        ));
        // Two busy-host explained advisory landings on tree-2 and tree-3 -> still only 1 unexplained!
        push_landed(
            &mut events,
            "bh1",
            "v-bh1",
            "run-bh1",
            Some("tree-2"),
            13_000,
            true,
        );
        push_landed(
            &mut events,
            "bh2",
            "v-bh2",
            "run-bh2",
            Some("tree-3"),
            14_000,
            true,
        );

        let mut c1 = Collector::new();
        for ev in &events {
            c1.observe_event(ev);
        }
        let r1 = c1.finish().report;
        assert_eq!(r1.performance_items.len(), 1);
        let item1 = &r1.performance_items[0];
        assert_eq!(item1.state, PerformanceItemState::Active);
        assert!(
            !item1.priority,
            "1 unexplained + 2 busy-host must not escalate: {item1:?}"
        );
        assert_eq!(item1.recent_window_trees, 3);
        assert_eq!(item1.recent_unexplained_advisory_trees, 1);
        assert_eq!(item1.recent_busy_host_advisory_trees, 2);
        assert_eq!(item1.lifetime_advisory_landings, 4); // land-shared-1 + int-rt1 + bh1 + bh2

        // 2. Two more unexplained advisory landings -> 3/5 unexplained -> PRIORITY escalates!
        push_landed(
            &mut events,
            "u2",
            "v-u2",
            "run-u2",
            Some("tree-4"),
            12_500,
            false,
        );
        push_landed(
            &mut events,
            "u3",
            "v-u3",
            "run-u3",
            Some("tree-5"),
            15_000,
            false,
        );
        let mut c2 = Collector::new();
        for ev in &events {
            c2.observe_event(ev);
        }
        let r2 = c2.finish().report;
        let item2 = &r2.performance_items[0];
        assert_eq!(item2.state, PerformanceItemState::Active);
        assert!(item2.priority);
        assert_eq!(
            item2.priority_reasons,
            vec![PriorityReason::RecurringUnexplained]
        );
        assert_eq!(item2.recent_unexplained_advisory_trees, 3);

        // 3. Four within-target trees + one missing-tree within-target landing -> NOT recovered!
        for i in 1..=4 {
            push_landed(
                &mut events,
                &format!("ok-pre-{i}"),
                &format!("v-ok-pre-{i}"),
                &format!("run-ok-pre-{i}"),
                Some(&format!("tree-ok-pre-{i}")),
                8_000,
                false,
            );
        }
        push_landed(
            &mut events,
            "ok-missing",
            "v-ok-missing",
            "run-ok-missing",
            None,
            7_000,
            false,
        );
        let mut c3 = Collector::new();
        for ev in &events {
            c3.observe_event(ev);
        }
        let r3 = c3.finish().report;
        assert_eq!(r3.performance_items[0].state, PerformanceItemState::Active);
        assert_eq!(r3.performance_items[0].consecutive_within_target_trees, 0);

        // 4. Five successive within-target distinct landed trees -> RECOVERED!
        for i in 1..=5 {
            push_landed(
                &mut events,
                &format!("ok-{i}"),
                &format!("v-ok-{i}"),
                &format!("run-ok-{i}"),
                Some(&format!("tree-ok-{i}")),
                8_500,
                false,
            );
        }
        let mut c4 = Collector::new();
        for ev in &events {
            c4.observe_event(ev);
        }
        let r4 = c4.finish().report;
        let item4 = &r4.performance_items[0];
        assert_eq!(item4.state, PerformanceItemState::Recovered);
        assert!(!item4.priority);
        assert!(item4.recovered_at.is_some());
        assert_eq!(item4.consecutive_within_target_trees, 5);

        // 5. Reopen with a >=2x target (21s vs 10s) advisory overrun -> REOPENS same group with DoubleTargetRun priority!
        push_landed(
            &mut events,
            "reopen",
            "v-reopen",
            "run-reopen",
            Some("tree-reopen"),
            21_000,
            false,
        );
        let mut c5 = Collector::new();
        for ev in &events {
            c5.observe_event(ev);
        }
        // Also verify replaced-declaration labeling when current budget changed to 8s.
        let current = BTreeMap::from([(
            "unit".to_string(),
            CurrentDeclaration {
                declaration_digest: "sha256:decl-adv".into(),
                command_digest: sha256_digest(b"run-unit"),
                budget_ms: Some(8_000),
                policy_mode: PolicyMode::Advisory,
            },
        )]);
        let r5 = c5.finish_with_current(&current).report;
        assert_eq!(r5.performance_items.len(), 1);
        let item5 = &r5.performance_items[0];
        assert_eq!(item5.state, PerformanceItemState::Active);
        assert_eq!(item5.reopened_count, 1);
        assert!(item5.last_reopened_at.is_some());
        assert!(item5.recovered_at.is_none());
        assert!(item5.priority);
        assert!(item5
            .priority_reasons
            .contains(&PriorityReason::DoubleTargetRun));
        assert!(item5.replaced);
        assert!(r5.groups[0].replaced);
        assert_eq!(item5.peak_excess_ms, Some(11_000));
        assert_eq!(item5.worst_run_ms, Some(21_000));
        assert_eq!(item5.lifetime_advisory_overrun_trees, 6);
        assert_eq!(item5.lifetime_busy_host_advisory_trees, 2);
        assert_eq!(item5.lifetime_unexplained_advisory_trees, 4);
        assert!(item5.affected_changes.contains(&"m1".to_string()));
        assert!(item5.affected_changes.contains(&"reopen".to_string()));
        assert!(item5.receipt_links.contains(&"v-shared-1".to_string()));
        assert!(item5.receipt_links.contains(&"v-reopen".to_string()));
    }
}
